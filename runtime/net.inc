/* std.net: sockets, DNS, TLS and HTTP. Included at the end of rt.c.
 *
 * Sockets live in a table and programs hold ids (index + generation), so a
 * stale id is an error and never reaches another socket. Each socket has an
 * owner: the arena its value lives in, and the task. It is closed when either
 * ends. Copying the value out (into a message, a result, an outer variable)
 * moves ownership along; lending it to a `spawn` block does not.
 *
 * All sockets are non-blocking. Waits poll in 100 ms slices, which is how a
 * stopped routine, or a socket closed by another one, gets noticed.
 */

enum { SOCK_CONN = 1, SOCK_LISTENER, SOCK_UDP };

typedef struct sock {
    int fd, kind;
    int dgram;             /* message based: one read is one datagram */
    int refs;              /* calls using it now; freed at 0 once closed */
    atomic_int closed;
    int reading, writing;  /* one reader and one writer at a time */
    rt_arena *arena;
    void *task;            /* owner; NULL is main, IN_TRANSIT is nobody yet */
    void *tls;             /* curl handle, for TLS connections */
    pthread_mutex_t tls_lock;
    char *buf;             /* received but not yet returned */
    size_t start, len, cap;
} sock;
#define IN_TRANSIT ((void *)-1)

/* With table_lock held: who owns a socket, and how many each owner has, so
 * the end of a task or an arena only looks for sockets when it has some. */
static void sock_owner(sock *s, rt_arena *a, void *task) {
    if (s->arena) atomic_fetch_sub(&s->arena->nsock, 1);
    if (s->task && s->task != IN_TRANSIT) atomic_fetch_sub(&((rt_task *)s->task)->nsock, 1);
    s->arena = a;
    s->task = task;
    if (a) atomic_fetch_add(&a->nsock, 1);
    if (task && task != IN_TRANSIT) atomic_fetch_add(&((rt_task *)task)->nsock, 1);
}

typedef struct {
    sock *s;
    uint32_t gen;
} slot;

static pthread_mutex_t table_lock = PTHREAD_MUTEX_INITIALIZER;
static slot *table;
static int table_len;

/* ---------- libcurl ----------
 *
 * TLS and HTTP go through the system's libcurl, loaded on first use: no build
 * dependency, and certificates come from the system. Capabilities are checked
 * on the URL as parsed here. curl never follows redirects or uses a proxy by
 * itself, since both would contact an unchecked host.
 */

typedef void CURL;
static struct {
    int ok;
    CURL *(*init)(void);
    int (*setopt)(CURL *, int, ...);
    int (*perform)(CURL *);
    int (*getinfo)(CURL *, int, ...);
    void (*cleanup)(CURL *);
    const char *(*strerror)(int);
    int (*send)(CURL *, const void *, size_t, size_t *);
    int (*recv)(CURL *, void *, size_t, size_t *);
    void *(*slist_append)(void *, const char *);
    void (*slist_free)(void *);
} curl;
static pthread_once_t curl_once = PTHREAD_ONCE_INIT;

static void curl_load(void) {
    static const char *const names[] = {"libcurl.so.4", "libcurl-gnutls.so.4", "/usr/lib/libcurl.4.dylib",
                                        "libcurl.4.dylib"};
    void *h = NULL;
    for (size_t i = 0; i < sizeof names / sizeof *names && !h; i++) h = dlopen(names[i], RTLD_NOW | RTLD_LOCAL);
    if (!h) return;
    int (*global_init)(long);
    /* POSIX's way to turn dlsym results into function pointers. */
    *(void **)&global_init = dlsym(h, "curl_global_init");
    *(void **)&curl.init = dlsym(h, "curl_easy_init");
    *(void **)&curl.setopt = dlsym(h, "curl_easy_setopt");
    *(void **)&curl.perform = dlsym(h, "curl_easy_perform");
    *(void **)&curl.getinfo = dlsym(h, "curl_easy_getinfo");
    *(void **)&curl.cleanup = dlsym(h, "curl_easy_cleanup");
    *(void **)&curl.strerror = dlsym(h, "curl_easy_strerror");
    *(void **)&curl.send = dlsym(h, "curl_easy_send");
    *(void **)&curl.recv = dlsym(h, "curl_easy_recv");
    *(void **)&curl.slist_append = dlsym(h, "curl_slist_append");
    *(void **)&curl.slist_free = dlsym(h, "curl_slist_free_all");
    curl.ok = global_init && curl.send && curl.recv && curl.slist_append && curl.slist_free && curl.init && curl.setopt && curl.perform && curl.getinfo && curl.cleanup &&
              curl.strerror && global_init(3 /* CURL_GLOBAL_ALL */) == 0;
}

typedef struct {
    char *buf;
    size_t len, cap, max;
    int too_big;
} fetch_buf;

static size_t fetch_write(char *data, size_t size, size_t n, void *arg) {
    fetch_buf *b = arg;
    n *= size;
    if (n > b->max - b->len) {
        b->too_big = 1;
        return 0; /* curl reports a write error */
    }
    if (b->len + n > b->cap) {
        size_t cap = (b->len + n) * 2;
        char *nb = realloc(b->buf, cap);
        if (!nb) return 0;
        b->buf = nb;
        b->cap = cap;
    }
    if (n) memcpy(b->buf + b->len, data, n);
    b->len += n;
    return n;
}

/* Called by curl about once a second, or more: stops when the routine is. */
/* Runs on a helper thread: `arg` is the routine's cancel flag. */
static int fetch_progress(void *arg, int64_t a, int64_t b, int64_t c, int64_t d) {
    (void)a, (void)b, (void)c, (void)d;
    return arg && atomic_load((atomic_int *)arg);
}

/* Must accept exactly what `parse_url` in src/ast.rs accepts. Returns the
 * rest of the URL (path, query), or NULL. `host` needs 254 bytes. */
static const char *parse_url(const char *url, int *tls, char *host, int64_t *port) {
    if (strncmp(url, "https://", 8) == 0) *tls = 1, url += 8;
    else if (strncmp(url, "http://", 7) == 0) *tls = 0, url += 7;
    else return NULL;
    size_t n = strcspn(url, ":/?#");
    if (n == 0 || n > 253) return NULL;
    for (size_t i = 0; i < n; i++) {
        char c = url[i];
        if (c >= 'A' && c <= 'Z') c = (char)(c + 32);
        if (!((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '.' || c == '-')) return NULL;
        host[i] = c;
    }
    host[n] = 0;
    url += n;
    *port = *tls ? 443 : 80;
    if (*url == ':') {
        size_t d = strspn(++url, "0123456789");
        if (d == 0 || d > 5) return NULL;
        *port = strtoll(url, NULL, 10);
        url += d;
        if (*port < 1 || *port > 65535) return NULL;
    }
    if (*url && !strchr("/?#", *url)) return NULL;
    for (const char *p = url; *p; p++) {
        if (*p < 0x21 || *p > 0x7e || *p == '\\') return NULL;
    }
    return url;
}


/* OpenSSL may raise SIGPIPE on a dead connection: hold it back around curl. */
typedef struct {
    sigset_t old;
    int was_pending;
} pipe_guard;

static pipe_guard pipe_guard_begin(void) {
    pipe_guard g;
    sigset_t set, pending;
    sigemptyset(&set);
    sigaddset(&set, SIGPIPE);
    sigpending(&pending);
    g.was_pending = sigismember(&pending, SIGPIPE);
    pthread_sigmask(SIG_BLOCK, &set, &g.old);
    return g;
}

static void pipe_guard_end(pipe_guard g) {
    sigset_t set, pending;
    sigpending(&pending);
    if (!g.was_pending && sigismember(&pending, SIGPIPE)) {
        int sig;
        sigemptyset(&set);
        sigaddset(&set, SIGPIPE);
        sigwait(&set, &sig);
    }
    pthread_sigmask(SIG_SETMASK, &g.old, NULL);
}

/* ---------- the table (all with table_lock held) ---------- */

static void poller_forget(int fd);

static void sock_free(sock *s) {
    poller_forget(s->fd); /* the number may soon be a new socket's */
    if (s->tls) {
        pipe_guard g = pipe_guard_begin();
        curl.cleanup(s->tls);
        pipe_guard_end(g);
    } else {
        close(s->fd);
    }
    pthread_mutex_destroy(&s->tls_lock);
    free(s->buf);
    free(s);
}

static slot *slot_of(int64_t id) {
    int64_t i = (id & 0xffffffff) - 1;
    if (i < 0 || i >= table_len || !table[i].s || table[i].gen != (uint32_t)(id >> 32)) return NULL;
    return &table[i];
}

static void slot_close(slot *sl) {
    sock *s = sl->s;
    sl->s = NULL;
    sl->gen = (sl->gen + 1) & 0x7fffffff;
    sock_owner(s, NULL, NULL);
    atomic_fetch_sub(&rt_live_sockets, 1);
    atomic_store(&s->closed, 1);
    poller_closed(s->fd); /* whoever waits on it notices now */
    if (s->refs == 0) sock_free(s);
    else if (!s->tls) shutdown(s->fd, SHUT_RDWR);
}

/* ---------- ownership ---------- */

static int64_t sock_add(int fd, int kind, void *tls) {
    /* Some libcurl builds can't use descriptors past 1023, so with many sockets
     * open, ours move up and leave the low numbers to curl. */
    if (!tls && fd >= 128 && fd < 1024) {
        int high = fcntl(fd, F_DUPFD, 1024);
        if (high >= 0) {
            close(fd);
            fd = high;
        }
    }
    sock *s = calloc(1, sizeof *s);
    if (!s) rt_crash("out of memory", RT_NOWHERE);
    s->fd = fd;
    s->kind = kind;
    s->tls = tls;
    pthread_mutex_init(&s->tls_lock, NULL);
    fcntl(fd, F_SETFD, FD_CLOEXEC);
    fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK);
#ifdef SO_NOSIGPIPE
    int on = 1;
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof on);
#endif
    pthread_mutex_lock(&table_lock);
    int i = 0;
    while (i < table_len && table[i].s) i++;
    if (i == table_len) {
        int n = table_len ? table_len * 2 : 16;
        slot *t = realloc(table, sizeof(slot) * (size_t)n);
        if (!t) {
            pthread_mutex_unlock(&table_lock);
            rt_crash("out of memory", RT_NOWHERE);
        }
        memset(t + table_len, 0, sizeof(slot) * (size_t)(n - table_len));
        table = t;
        table_len = n;
    }
    table[i].s = s;
    sock_owner(s, cur_arena, cur_task);
    int64_t id = ((int64_t)table[i].gen << 32) | (i + 1);
    atomic_fetch_add(&rt_live_sockets, 1);
    pthread_mutex_unlock(&table_lock);
    return id;
}

static _Thread_local rt_arena *sock_home;

static void sock_home_set(rt_arena *a) {
    sock_home = a;
}

static rt_arena *sock_home_get(void) {
    return sock_home;
}

void rt_sock_home(rt_arena *home) {
    sock_home = home;
}

void rt_close_sockets_of(rt_arena *a) {
    sockets_close_arena(a);
}

int64_t rt_sock_adopt(int64_t id) {
    pthread_mutex_lock(&table_lock);
    slot *sl = slot_of(id);
    if (sl) {
        sock *s = sl->s;
        int sending = cur_arena->owner == RT_NO_OWNER;
        /* A lent socket stays with its owner, unless it is sent away. */
        if (sending || s->task == IN_TRANSIT || s->task == cur_task)
            sock_owner(s, sock_home && !sending ? sock_home : cur_arena, sending ? IN_TRANSIT : (void *)cur_task);
    }
    pthread_mutex_unlock(&table_lock);
    return id;
}

static void sockets_close_arena(rt_arena *a) {
    if (atomic_load(&a->nsock) == 0) return;
    pthread_mutex_lock(&table_lock);
    for (int i = 0; i < table_len; i++) {
        if (table[i].s && table[i].s->arena == a) slot_close(&table[i]);
    }
    pthread_mutex_unlock(&table_lock);
}

/* `keep`: the result may hold sockets, so leave them for the parent to adopt. */
static void sockets_task_end(rt_task *t, int keep) {
    if (atomic_load(&t->nsock) == 0) return;
    pthread_mutex_lock(&table_lock);
    for (int i = 0; i < table_len; i++) {
        if (!table[i].s || table[i].s->task != t) continue;
        if (keep) sock_owner(table[i].s, table[i].s->arena, IN_TRANSIT);
        else slot_close(&table[i]);
    }
    pthread_mutex_unlock(&table_lock);
}

/* ---------- using a socket ---------- */

enum { USE_ANY = 0, USE_READ, USE_WRITE };

/* Take a socket for one call; NULL (with *err set) if closed or busy. */
static sock *sock_take(int64_t id, int use, rt_error *err) {
    pthread_mutex_lock(&table_lock);
    slot *sl = slot_of(id);
    sock *s = sl ? sl->s : NULL;
    const char *why = NULL;
    if (!s) why = "the socket is closed";
    else if (use == USE_READ && s->reading) why = "another routine is reading from this connection";
    else if (use == USE_WRITE && s->writing) why = "another routine is writing to this connection";
    else {
        s->refs++;
        if (use == USE_READ) s->reading = 1;
        if (use == USE_WRITE) s->writing = 1;
    }
    pthread_mutex_unlock(&table_lock);
    if (why) {
        *err = error_text("%s%s", why, "");
        return NULL;
    }
    return s;
}

static void sock_release(sock *s, int use) {
    pthread_mutex_lock(&table_lock);
    if (use == USE_READ) s->reading = 0;
    if (use == USE_WRITE) s->writing = 0;
    if (--s->refs == 0 && atomic_load(&s->closed)) sock_free(s);
    pthread_mutex_unlock(&table_lock);
}

static int64_t deadline_after(int64_t timeout) {
    int64_t now = now_ns();
    if (timeout < 0) timeout = 0;
    return timeout > INT64_MAX - now ? INT64_MAX : now + timeout;
}

/* Wait until `fd` is ready. deadline < 0 waits for ever. The routine parks
 * meanwhile (sched.inc), so waiting costs no thread. */
static int wait_fd(int fd, atomic_int *closed, short events, int64_t deadline) {
    return park_fd(fd, closed, events, deadline);
}

static const char *wait_text(int w) {
    return w == WAIT_TIMEOUT ? "timed out" : "the socket was closed";
}

/* ---------- addresses ---------- */

static rt_addr addr_of(const struct sockaddr_storage *ss, socklen_t len) {
    char host[NI_MAXHOST] = "", port[16] = "0";
    getnameinfo((const struct sockaddr *)ss, len, host, sizeof host, port, sizeof port, NI_NUMERICHOST | NI_NUMERICSERV);
    return (rt_addr){copy_out(host, (int64_t)strlen(host)), strtoll(port, NULL, 10)};
}

/* Copy a host argument; NULL with *err set when it can't be one. */
static char *host_arg(rt_str host_s, rt_error *err) {
    if (host_s.len == 0 || host_s.len > 253 || has_nul(host_s)) {
        *err = error_text("bad host name%s%s", "", "");
        return NULL;
    }
    return cstr(host_s);
}

typedef struct {
    char *host, port[16];
    struct addrinfo hints, *res;
    int rc;
} lookup_job;

static void lookup_on_helper(void *arg) {
    lookup_job *j = arg;
    j->rc = getaddrinfo(j->host, j->port, &j->hints, &j->res);
}

typedef struct {
    struct sockaddr_storage addr;
    socklen_t len;
    char name[NI_MAXHOST];
    int rc;
} name_job;

static void name_on_helper(void *arg) {
    name_job *j = arg;
    j->rc = getnameinfo((struct sockaddr *)&j->addr, j->len, j->name, sizeof j->name, NULL, 0, NI_NAMEREQD);
}

static int resolve(const char *host, int64_t port, int family, int type, int flags, struct addrinfo **res, const char *what,
                   rt_error *err) {
    char portstr[16];
    snprintf(portstr, sizeof portstr, "%lld", (long long)port);
    lookup_job *j = calloc(1, sizeof *j);
    if (!j || !(j->host = strdup(host))) rt_crash("out of memory", RT_NOWHERE);
    snprintf(j->port, sizeof j->port, "%s", portstr);
    j->hints.ai_family = family;
    j->hints.ai_socktype = type;
    j->hints.ai_flags = flags;
    rt_blocking(lookup_on_helper, j);
    int rc = j->rc;
    *res = j->res;
    free(j->host);
    free(j);
    if (rc != 0) *err = error_text("cannot resolve %s: %s", what, gai_strerror(rc));
    return rc;
}

/* Check port and capability; fills `what` with "host:port" for messages. */
static int target(char *what, size_t n, int kind, const char *host, int64_t port, int64_t min_port, rt_error *err,
                  const rt_caps *caps, rt_at line) {
    snprintf(what, n, "%s:%lld", host, (long long)port);
    require(caps, kind, what, host, port, line);
    if (port < min_port || port > 65535) {
        *err = error_text("bad port in %s%s", what, "");
        return 1;
    }
    return 0;
}

int rt_net_lookup(rt_str host_s, rt_strs *out, rt_error *err, const rt_caps *caps, rt_at line) {
    char *host = host_arg(host_s, err);
    if (!host) return 1;
    require(caps, RT_CAP_NET, host, host, -1, line);
    struct addrinfo *res;
    if (resolve(host, 0, AF_UNSPEC, SOCK_STREAM, 0, &res, host, err)) {
        free(host);
        return 1;
    }
    int64_t n = 0;
    for (struct addrinfo *a = res; a; a = a->ai_next) n++;
    out->ptr = rt_alloc(n * (int64_t)sizeof(rt_str));
    for (struct addrinfo *a = res; a; a = a->ai_next) {
        char ip[NI_MAXHOST];
        if (getnameinfo(a->ai_addr, a->ai_addrlen, ip, sizeof ip, NULL, 0, NI_NUMERICHOST) != 0) continue;
        out->ptr[out->len++] = copy_out(ip, (int64_t)strlen(ip));
    }
    freeaddrinfo(res);
    free(host);
    return 0;
}

int rt_net_reverse(rt_str ip_s, rt_str *out, rt_error *err, const rt_caps *caps, rt_at line) {
    char *ip = host_arg(ip_s, err);
    if (!ip) return 1;
    require(caps, RT_CAP_NET, ip, ip, -1, line);
    struct addrinfo *res;
    int failed = resolve(ip, 0, AF_UNSPEC, SOCK_STREAM, AI_NUMERICHOST, &res, ip, err);
    if (!failed) {
        name_job *j = calloc(1, sizeof *j);
        if (!j) rt_crash("out of memory", line);
        memcpy(&j->addr, res->ai_addr, res->ai_addrlen);
        j->len = (socklen_t)res->ai_addrlen;
        rt_blocking(name_on_helper, j);
        int rc = j->rc;
        if (rc != 0) *err = error_text("no name for %s: %s", ip, gai_strerror(rc));
        else *out = copy_out(j->name, (int64_t)strlen(j->name));
        free(j);
        failed = rc != 0;
        freeaddrinfo(res);
    }
    free(ip);
    return failed;
}

/* ---------- opening sockets ---------- */

static int dial(rt_str host_s, int64_t port, int64_t timeout, int type, int64_t *out, rt_error *err, const rt_caps *caps,
                rt_at line) {
    char *host = host_arg(host_s, err), what[300];
    if (!host) return 1;
    int64_t deadline = deadline_after(timeout);
    struct addrinfo *res = NULL;
    if (target(what, sizeof what, RT_CAP_NET, host, port, 1, err, caps, line) ||
        resolve(host, port, AF_UNSPEC, type, 0, &res, what, err)) {
        free(host);
        return 1;
    }
    free(host);
    int fd = -1, w = WAIT_READY;
    const char *why = "no address";
    for (struct addrinfo *a = res; a && w == WAIT_READY; a = a->ai_next) {
        fd = socket(a->ai_family, a->ai_socktype, a->ai_protocol);
        if (fd < 0) {
            why = strerror(errno);
            continue;
        }
        fcntl(fd, F_SETFD, FD_CLOEXEC);
        fcntl(fd, F_SETFL, O_NONBLOCK);
        int e = connect(fd, a->ai_addr, a->ai_addrlen) == 0 ? 0 : errno;
        if (e == EINPROGRESS) {
            w = wait_fd(fd, NULL, POLLOUT, deadline);
            socklen_t el = sizeof e;
            if (w == WAIT_READY) getsockopt(fd, SOL_SOCKET, SO_ERROR, &e, &el);
            else why = wait_text(w);
        }
        if (e == 0) break;
        if (w == WAIT_READY) why = strerror(e);
        close(fd);
        fd = -1;
    }
    freeaddrinfo(res);
    if (w == WAIT_CANCELLED) rt_cancelled();
    if (fd < 0) {
        *err = error_text("cannot connect to %s: %s", what, why);
        return 1;
    }
    *out = sock_add(fd, SOCK_CONN, NULL);
    if (type == SOCK_DGRAM) {
        pthread_mutex_lock(&table_lock);
        slot_of(*out)->s->dgram = 1;
        pthread_mutex_unlock(&table_lock);
    }
    return 0;
}

int rt_net_dial(rt_str host, int64_t port, int64_t timeout, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line) {
    return dial(host, port, timeout, SOCK_STREAM, out, err, caps, line);
}

int rt_net_dial_udp(rt_str host, int64_t port, int64_t timeout, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line) {
    return dial(host, port, timeout, SOCK_DGRAM, out, err, caps, line);
}

static int bind_to(rt_str ip_s, int64_t port, int type, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line) {
    char *ip = host_arg(ip_s, err), what[300];
    if (!ip) return 1;
    struct addrinfo *res = NULL;
    if (target(what, sizeof what, RT_CAP_NET_LISTEN, ip, port, 0, err, caps, line) ||
        resolve(ip, port, AF_UNSPEC, type, AI_NUMERICHOST | AI_PASSIVE, &res, what, err)) {
        free(ip);
        return 1;
    }
    free(ip);
    int fd = socket(res->ai_family, res->ai_socktype, res->ai_protocol), on = 1;
    int ok = fd >= 0;
    if (ok && type == SOCK_STREAM) setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof on);
    ok = ok && bind(fd, res->ai_addr, res->ai_addrlen) == 0 && (type == SOCK_DGRAM || listen(fd, 512) == 0);
    if (!ok) {
        *err = error_text("cannot listen on %s: %s", what, strerror(errno));
        if (fd >= 0) close(fd);
    }
    freeaddrinfo(res);
    if (!ok) return 1;
    *out = sock_add(fd, type == SOCK_STREAM ? SOCK_LISTENER : SOCK_UDP, NULL);
    return 0;
}

int rt_net_listen(rt_str ip, int64_t port, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line) {
    return bind_to(ip, port, SOCK_STREAM, out, err, caps, line);
}

int rt_net_listen_udp(rt_str ip, int64_t port, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line) {
    return bind_to(ip, port, SOCK_DGRAM, out, err, caps, line);
}

int rt_listener_accept(int64_t id, int64_t *out, rt_error *err, rt_at line) {
    (void)line;
    sock *s = sock_take(id, USE_ANY, err);
    if (!s) return 1;
    for (;;) {
        int fd = accept(s->fd, NULL, NULL);
        if (fd >= 0) {
            sock_release(s, USE_ANY);
            *out = sock_add(fd, SOCK_CONN, NULL);
            return 0;
        }
        int e = errno, w = WAIT_READY;
        if (e == EINTR || e == ECONNABORTED) continue;
        if (e == EAGAIN || e == EWOULDBLOCK) w = wait_fd(s->fd, &s->closed, POLLIN, -1);
        if (w == WAIT_READY && (e == EAGAIN || e == EWOULDBLOCK)) continue;
        int closed = atomic_load(&s->closed);
        sock_release(s, USE_ANY);
        if (w == WAIT_CANCELLED) rt_cancelled();
        *err = error_text("cannot accept: %s%s", closed ? wait_text(WAIT_CLOSED) : strerror(e), "");
        return 1;
    }
}

/* ---------- reading and writing ---------- */

/* One receive: bytes read, 0 at the end, or -1 with *why (NULL: would block). */
static ssize_t raw_recv(sock *s, void *p, size_t n, const char **why) {
    *why = NULL;
    if (s->tls) {
        size_t got = 0;
        pthread_mutex_lock(&s->tls_lock);
        pipe_guard g = pipe_guard_begin();
        int rc = curl.recv(s->tls, p, n, &got);
        pipe_guard_end(g);
        pthread_mutex_unlock(&s->tls_lock);
        if (rc == 0) return (ssize_t)got;
        if (rc != 81 /* CURLE_AGAIN */) *why = curl.strerror(rc);
        return -1;
    }
    ssize_t got;
    do got = recv(s->fd, p, n, 0);
    while (got < 0 && errno == EINTR);
    if (got < 0 && errno != EAGAIN && errno != EWOULDBLOCK) *why = strerror(errno);
    return got;
}

static ssize_t raw_send(sock *s, const void *p, size_t n, const char **why) {
    *why = NULL;
    if (s->tls) {
        size_t put = 0;
        pthread_mutex_lock(&s->tls_lock);
        pipe_guard g = pipe_guard_begin();
        int rc = curl.send(s->tls, p, n, &put);
        pipe_guard_end(g);
        pthread_mutex_unlock(&s->tls_lock);
        if (rc == 0) return (ssize_t)put;
        if (rc != 81) *why = curl.strerror(rc);
        return -1;
    }
    int flags = 0;
#ifdef MSG_NOSIGNAL
    flags = MSG_NOSIGNAL;
#endif
    ssize_t put;
    do put = send(s->fd, p, n, flags);
    while (put < 0 && errno == EINTR);
    if (put < 0 && errno != EAGAIN && errno != EWOULDBLOCK) *why = strerror(errno);
    return put;
}

/* Receive, waiting if needed. Returns like raw_recv, but -1 always has *why.
 * Unwinds (after releasing the socket) when the routine is stopped. */
static ssize_t recv_wait(sock *s, void *p, size_t n, int64_t deadline, const char **why) {
    for (;;) {
        ssize_t got = raw_recv(s, p, n, why);
        if (got >= 0 || *why) {
            if (atomic_load(&s->closed)) {
                *why = wait_text(WAIT_CLOSED);
                return -1;
            }
            return got;
        }
        int w = wait_fd(s->fd, &s->closed, POLLIN, deadline);
        if (w == WAIT_CANCELLED) {
            sock_release(s, USE_READ);
            rt_cancelled();
        }
        if (w != WAIT_READY) {
            *why = wait_text(w);
            return -1;
        }
    }
}

enum { MAX_READ = 1 << 30 };

static int read_failed(sock *s, const char *why, rt_error *err) {
    *err = error_text("cannot read: %s%s", why, "");
    sock_release(s, USE_READ);
    return 1;
}

int rt_conn_read(int64_t id, int64_t max, int64_t timeout, rt_bytes *out, rt_error *err, rt_at line) {
    if (max < 1 || max > MAX_READ) rt_crash("read size must be between 1 and 1073741824", line);
    sock *s = sock_take(id, USE_READ, err);
    if (!s) return 1;
    if (s->len > 0) {
        size_t n = s->len < (size_t)max ? s->len : (size_t)max;
        rt_str c = copy_out(s->buf + s->start, (int64_t)n);
        *out = (rt_bytes){(uint8_t *)c.ptr, c.len};
        s->start += n;
        s->len -= n;
        sock_release(s, USE_READ);
        return 0;
    }
    /* Never hold more than 1 MB for one receive, whatever `max` says. */
    size_t room = max > (1 << 20) ? (1 << 20) : (size_t)max;
    /* From the routine's arena, so a stop in the middle can't leak it. */
    uint8_t *buf = rt_alloc((int64_t)room);
    const char *why;
    ssize_t got = recv_wait(s, buf, room, deadline_after(timeout), &why);
    if (got < 0) return read_failed(s, why, err);
    int end = got == 0 && !s->dgram;
    sock_release(s, USE_READ);
    *out = (rt_bytes){buf, got};
    return end ? 2 : 0;
}

/* Receive more into s->buf. Returns like recv_wait. */
static ssize_t fill(sock *s, int64_t deadline, const char **why) {
    if (s->start > 0) {
        memmove(s->buf, s->buf + s->start, s->len);
        s->start = 0;
    }
    if (s->cap - s->len < 4096) {
        size_t cap = s->cap ? s->cap * 2 : 16384;
        char *nb = realloc(s->buf, cap);
        if (!nb) {
            *why = "out of memory";
            return -1;
        }
        s->buf = nb;
        s->cap = cap;
    }
    ssize_t got = recv_wait(s, s->buf + s->len, s->cap - s->len, deadline, why);
    if (got > 0) s->len += (size_t)got;
    return got;
}

static int take_buffered(sock *s, size_t n, rt_bytes *out) {
    rt_str c = copy_out(s->buf ? s->buf + s->start : "", (int64_t)n);
    *out = (rt_bytes){(uint8_t *)c.ptr, c.len};
    s->start += n;
    s->len -= n;
    sock_release(s, USE_READ);
    return 0;
}

int rt_conn_read_exact(int64_t id, int64_t n, int64_t timeout, rt_bytes *out, rt_error *err, rt_at line) {
    if (n < 0 || n > MAX_READ) rt_crash("read size must be between 0 and 1073741824", line);
    sock *s = sock_take(id, USE_READ, err);
    if (!s) return 1;
    int64_t deadline = deadline_after(timeout);
    while (s->len < (size_t)n) {
        const char *why;
        ssize_t got = fill(s, deadline, &why);
        if (got < 0) return read_failed(s, why, err);
        if (got == 0) {
            char text[96];
            snprintf(text, sizeof text, "the connection ended after %zu of %lld bytes", s->len, (long long)n);
            return read_failed(s, text, err);
        }
    }
    return take_buffered(s, (size_t)n, out);
}

int rt_conn_read_until(int64_t id, rt_str delim, int64_t max, int64_t timeout, rt_bytes *out, rt_error *err, rt_at line) {
    if (delim.len == 0) rt_crash("empty separator", line);
    if (max < 1 || max > MAX_READ) rt_crash("read size must be between 1 and 1073741824", line);
    sock *s = sock_take(id, USE_READ, err);
    if (!s) return 1;
    int64_t deadline = deadline_after(timeout);
    size_t scanned = 0, dl = (size_t)delim.len;
    for (;;) {
        const char *p = s->buf + s->start;
        for (; scanned + dl <= s->len && scanned + dl <= (size_t)max; scanned++) {
            if (memcmp(p + scanned, delim.ptr, dl) == 0) return take_buffered(s, scanned + dl, out);
        }
        if (s->len >= (size_t)max) {
            char text[96];
            snprintf(text, sizeof text, "no separator within %lld bytes", (long long)max);
            return read_failed(s, text, err);
        }
        const char *why;
        ssize_t got = fill(s, deadline, &why);
        if (got < 0) return read_failed(s, why, err);
        if (got == 0) {
            if (s->len > 0) return read_failed(s, "the connection ended before the separator", err);
            sock_release(s, USE_READ);
            return 2;
        }
    }
}

int rt_conn_write(int64_t id, rt_bytes data, int64_t timeout, rt_error *err, rt_at line) {
    (void)line;
    sock *s = sock_take(id, USE_WRITE, err);
    if (!s) return 1;
    int64_t deadline = deadline_after(timeout), done = 0;
    int first = 1; /* an empty datagram is still sent */
    while (done < data.len || (first && s->dgram)) {
        first = 0;
        const char *why;
        ssize_t put = raw_send(s, data.ptr + done, (size_t)(data.len - done), &why);
        int w = WAIT_READY;
        if (put >= 0) {
            done += put;
            continue;
        }
        if (!why) w = wait_fd(s->fd, &s->closed, POLLOUT, deadline);
        if (w == WAIT_CANCELLED) {
            sock_release(s, USE_WRITE);
            rt_cancelled();
        }
        if (!why && w == WAIT_READY) {
            first = 1;
            continue;
        }
        char sent[64];
        snprintf(sent, sizeof sent, " (%lld of %lld bytes sent)", (long long)done, (long long)data.len);
        *err = error_text("cannot write: %s%s", why ? why : wait_text(w), sent);
        sock_release(s, USE_WRITE);
        return 1;
    }
    sock_release(s, USE_WRITE);
    return 0;
}

/* ---------- UDP ---------- */

int rt_udp_send(int64_t id, rt_str host_s, int64_t port, rt_bytes data, rt_error *err, const rt_caps *caps, rt_at line) {
    char *host = host_arg(host_s, err), what[300];
    if (!host) return 1;
    if (target(what, sizeof what, RT_CAP_NET, host, port, 1, err, caps, line)) {
        free(host);
        return 1;
    }
    sock *s = sock_take(id, USE_ANY, err);
    if (!s) {
        free(host);
        return 1;
    }
    struct sockaddr_storage me;
    socklen_t ml = sizeof me;
    getsockname(s->fd, (struct sockaddr *)&me, &ml);
    struct addrinfo *res = NULL;
    int failed = resolve(host, port, me.ss_family, SOCK_DGRAM, 0, &res, what, err), w = WAIT_READY;
    free(host);
    while (!failed) {
        ssize_t n = sendto(s->fd, data.ptr, (size_t)data.len, 0, res->ai_addr, res->ai_addrlen);
        if (n >= 0) break;
        if (errno == EINTR) continue;
        const char *why = strerror(errno);
        if (errno == EAGAIN || errno == EWOULDBLOCK) {
            w = wait_fd(s->fd, &s->closed, POLLOUT, -1);
            if (w == WAIT_READY) continue;
            why = wait_text(w);
        }
        *err = error_text("cannot send to %s: %s", what, why);
        failed = 1;
    }
    if (res) freeaddrinfo(res);
    sock_release(s, USE_ANY);
    if (w == WAIT_CANCELLED) rt_cancelled();
    return failed;
}

int rt_udp_recv(int64_t id, int64_t max, int64_t timeout, rt_packet *out, rt_error *err, rt_at line) {
    if (max < 1 || max > 65536) rt_crash("packet size must be between 1 and 65536", line);
    sock *s = sock_take(id, USE_ANY, err);
    if (!s) return 1;
    int64_t deadline = deadline_after(timeout);
    uint8_t *buf = rt_alloc(max);
    for (;;) {
        struct sockaddr_storage from;
        socklen_t fl = sizeof from;
        ssize_t n = recvfrom(s->fd, buf, (size_t)max, 0, (struct sockaddr *)&from, &fl);
        if (n >= 0 && !atomic_load(&s->closed)) {
            sock_release(s, USE_ANY);
            *out = (rt_packet){addr_of(&from, fl), {buf, n}};
            return 0;
        }
        if (n < 0 && errno == EINTR) continue;
        const char *why = n < 0 ? strerror(errno) : wait_text(WAIT_CLOSED);
        if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
            int w = wait_fd(s->fd, &s->closed, POLLIN, deadline);
            if (w == WAIT_READY) continue;
            if (w == WAIT_CANCELLED) {
                sock_release(s, USE_ANY);
                rt_cancelled();
            }
            why = wait_text(w);
        }
        *err = error_text("cannot receive: %s%s", why, "");
        sock_release(s, USE_ANY);
        return 1;
    }
}

/* ---------- everything else on a socket ---------- */

int rt_sock_close(int64_t id, rt_error *err, rt_at line) {
    (void)err, (void)line;
    pthread_mutex_lock(&table_lock);
    slot *sl = slot_of(id);
    if (sl) slot_close(sl); /* closing twice is fine */
    pthread_mutex_unlock(&table_lock);
    return 0;
}

static int sock_addr(int64_t id, int peer, rt_addr *out, rt_error *err) {
    sock *s = sock_take(id, USE_ANY, err);
    if (!s) return 1;
    struct sockaddr_storage ss;
    socklen_t n = sizeof ss;
    int rc = peer ? getpeername(s->fd, (struct sockaddr *)&ss, &n) : getsockname(s->fd, (struct sockaddr *)&ss, &n);
    if (rc != 0) *err = error_text("no address: %s%s", strerror(errno), "");
    else *out = addr_of(&ss, n);
    sock_release(s, USE_ANY);
    return rc != 0;
}

int rt_sock_local(int64_t id, rt_addr *out, rt_error *err, rt_at line) {
    (void)line;
    return sock_addr(id, 0, out, err);
}

int rt_conn_peer(int64_t id, rt_addr *out, rt_error *err, rt_at line) {
    (void)line;
    return sock_addr(id, 1, out, err);
}

static int sock_option(int64_t id, int level, int name, int value, const char *what, rt_error *err) {
    sock *s = sock_take(id, USE_ANY, err);
    if (!s) return 1;
    int rc = setsockopt(s->fd, level, name, &value, sizeof value);
    if (rc != 0) *err = error_text("cannot set %s: %s", what, strerror(errno));
    sock_release(s, USE_ANY);
    return rc != 0;
}

int rt_conn_nodelay(int64_t id, bool on, rt_error *err, rt_at line) {
    (void)line;
    return sock_option(id, IPPROTO_TCP, TCP_NODELAY, on, "nodelay", err);
}

int rt_conn_keepalive(int64_t id, bool on, rt_error *err, rt_at line) {
    (void)line;
    return sock_option(id, SOL_SOCKET, SO_KEEPALIVE, on, "keepalive", err);
}

int rt_udp_broadcast(int64_t id, bool on, rt_error *err, rt_at line) {
    (void)line;
    return sock_option(id, SOL_SOCKET, SO_BROADCAST, on, "broadcast", err);
}

int rt_sock_ttl(int64_t id, int64_t n, rt_error *err, rt_at line) {
    if (n < 1 || n > 255) rt_crash("ttl must be between 1 and 255", line);
    rt_addr a;
    if (sock_addr(id, 0, &a, err)) return 1;
    int v6 = memchr(a.f_ip.ptr, ':', (size_t)a.f_ip.len) != NULL;
    return v6 ? sock_option(id, IPPROTO_IPV6, IPV6_UNICAST_HOPS, (int)n, "ttl", err)
              : sock_option(id, IPPROTO_IP, IP_TTL, (int)n, "ttl", err);
}

int rt_conn_finish(int64_t id, rt_error *err, rt_at line) {
    (void)line;
    sock *s = sock_take(id, USE_WRITE, err);
    if (!s) return 1;
    const char *why = s->tls ? "a TLS connection can only be closed" : NULL;
    if (!why && shutdown(s->fd, SHUT_WR) != 0) why = strerror(errno);
    if (why) *err = error_text("cannot finish: %s%s", why, "");
    sock_release(s, USE_WRITE);
    return why != NULL;
}

/* ---------- TLS connections, through curl ---------- */

static long to_ms(int64_t ns) {
    if (ns <= 0) return 1; /* curl reads 0 as "no limit" */
    int64_t ms = (ns + 999999) / 1000000;
    return ms > INT32_MAX ? INT32_MAX : (long)ms;
}

/* A curl handle with the settings everything shares; NULL if unavailable. */
static CURL *curl_open(const char *url) {
    pthread_once(&curl_once, curl_load);
    CURL *c = curl.ok ? curl.init() : NULL;
    if (!c) return NULL;
    /* Option numbers are part of libcurl's stable ABI (curl/curl.h). */
    int bad = curl.setopt(c, 10002 /* URL */, url) | curl.setopt(c, 181 /* PROTOCOLS */, 3L /* http, https */) |
              curl.setopt(c, 52 /* FOLLOWLOCATION */, 0L) | curl.setopt(c, 10004 /* PROXY */, "") |
              curl.setopt(c, 64 /* SSL_VERIFYPEER */, 1L) | curl.setopt(c, 81 /* SSL_VERIFYHOST */, 2L) |
              curl.setopt(c, 99 /* NOSIGNAL */, 1L) | curl.setopt(c, 43 /* NOPROGRESS */, 0L) |
              curl.setopt(c, 20219 /* XFERINFOFUNCTION */, fetch_progress) |
              curl.setopt(c, 10057 /* XFERINFODATA */, (void *)rt_cancel_flag);
    if (bad) {
        curl.cleanup(c);
        return NULL;
    }
    return c;
}

typedef struct {
    CURL *c;
    int rc;
} perform_job;

static void perform_on_helper(void *arg) {
    perform_job *j = arg;
    pipe_guard g = pipe_guard_begin();
    j->rc = curl.perform(j->c);
    pipe_guard_end(g);
}

/* Everything curl writes to must be on the heap: the routine parks meanwhile. */
static int curl_perform(CURL *c) {
    perform_job *j = malloc(sizeof *j);
    if (!j) rt_crash("out of memory", RT_NOWHERE);
    j->c = c;
    rt_blocking(perform_on_helper, j);
    int rc = j->rc;
    free(j);
    return rc;
}

int rt_net_dial_tls(rt_str host_s, int64_t port, int64_t timeout, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line) {
    char *host = host_arg(host_s, err), what[300], url[320], parsed[254];
    if (!host) return 1;
    int bad = target(what, sizeof what, RT_CAP_NET, host, port, 1, err, caps, line), tls;
    free(host);
    if (bad) return 1;
    snprintf(url, sizeof url, "https://%s", what);
    if (!parse_url(url, &tls, parsed, &port)) {
        *err = error_text("bad host name in %s%s", what, "");
        return 1;
    }
    CURL *c = curl_open(url);
    if (!c) {
        *err = error_text("cannot connect to %s: %s", what, "libcurl is not installed on this system");
        return 1;
    }
    curl.setopt(c, 141 /* CONNECT_ONLY */, 1L);
    curl.setopt(c, 226 /* SSL_ENABLE_ALPN */, 0L);
    curl.setopt(c, 155 /* TIMEOUT_MS */, to_ms(timeout));
    int rc = curl_perform(c), fd = -1;
    if (rc == 0) curl.getinfo(c, 0x500000 + 44 /* ACTIVESOCKET */, &fd);
    if (rc != 0 || fd < 0) {
        curl.cleanup(c);
        if (rt_is_cancelled()) rt_cancelled();
        *err = error_text("cannot connect to %s: %s", what, rc ? curl.strerror(rc) : "no socket");
        return 1;
    }
    *out = sock_add(fd, SOCK_CONN, c);
    return 0;
}

/* ---------- HTTP ---------- */

static int same_text(const char *a, const char *b, size_t n) {
    return strlen(b) == n && strncasecmp(a, b, n) == 0;
}

/* A letter, digit or one of !#$%&'*+-.^_`|~ : what names may contain. */
static int is_token(rt_str s) {
    for (int64_t i = 0; i < s.len; i++) {
        char c = s.ptr[i];
        int ok = (c >= '0' && c <= '9') || (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') ||
                 (c && strchr("!#$%&'*+-.^_`|~", c));
        if (!ok) return 0;
    }
    return s.len > 0;
}

/* What one exchange produced. */
typedef struct {
    long status, version, port;
    fetch_buf head, body;
    char *next; /* where a redirect points */
    char ip[64];
    int64_t dns, connect, tls, first, total; /* microseconds since the start */
} exchange;

static void exchange_free(exchange *x) {
    free(x->head.buf);
    free(x->body.buf);
    free(x->next);
    memset(x, 0, sizeof *x);
}

static size_t head_write(char *data, size_t size, size_t n, void *arg) {
    fetch_buf *b = arg;
    /* A new status line (after "100 Continue") starts the headers over. */
    if (size * n >= 5 && memcmp(data, "HTTP/", 5) == 0) b->len = 0;
    return fetch_write(data, size, n, arg);
}

/* One request to `url`. Returns NULL, or why it failed. */
static const char *http_once(const rt_request *r, const char *url, const char *method, int with_body, int with_secrets,
                             int64_t deadline, exchange *x) {
    CURL *c = curl_open(url);
    if (!c) return "libcurl is not installed on this system";
    x->body.max = (size_t)r->f_max_bytes;
    x->head.max = 1 << 20;
    void *list = NULL;
    int typed = 0;
    const char *why = NULL;
    for (int64_t i = 0; i < r->f_headers.len && !why; i++) {
        rt_header h = r->f_headers.ptr[i];
        size_t nl = (size_t)h.f_name.len;
        if (same_text(h.f_name.ptr, "Content-Type", nl)) typed = 1;
        if (!with_secrets && (same_text(h.f_name.ptr, "Authorization", nl) || same_text(h.f_name.ptr, "Cookie", nl) ||
                              same_text(h.f_name.ptr, "Host", nl)))
            continue;
        size_t n = nl + (size_t)h.f_value.len + 4;
        char *l = malloc(n);
        /* curl's spelling for an empty value is "Name;" */
        if (l && h.f_value.len) snprintf(l, n, "%.*s: %.*s", (int)nl, h.f_name.ptr, (int)h.f_value.len, h.f_value.ptr);
        else if (l) snprintf(l, n, "%.*s;", (int)nl, h.f_name.ptr);
        void *nlst = l ? curl.slist_append(list, l) : NULL;
        free(l);
        if (nlst) list = nlst;
        else why = "out of memory";
    }
    if (with_body) {
        /* Send only what the program asked for. */
        void *a = curl.slist_append(list, "Expect:");
        if (a) list = a;
        if (!typed && (a = curl.slist_append(list, "Content-Type:")) != NULL) list = a;
        curl.setopt(c, 30120 /* POSTFIELDSIZE_LARGE */, (int64_t)r->f_body.len);
        curl.setopt(c, 10015 /* POSTFIELDS */, r->f_body.len ? (const char *)r->f_body.ptr : "");
    }
    if (strcmp(method, "HEAD") == 0) curl.setopt(c, 44 /* NOBODY */, 1L);
    curl.setopt(c, 10036 /* CUSTOMREQUEST */, method);
    curl.setopt(c, 10018 /* USERAGENT */, "routine");
    curl.setopt(c, 10023 /* HTTPHEADER */, list);
    curl.setopt(c, 20011 /* WRITEFUNCTION */, fetch_write);
    curl.setopt(c, 10001 /* WRITEDATA */, &x->body);
    curl.setopt(c, 20079 /* HEADERFUNCTION */, head_write);
    curl.setopt(c, 10029 /* HEADERDATA */, &x->head);
    curl.setopt(c, 155 /* TIMEOUT_MS */, to_ms(deadline - now_ns()));
    curl.setopt(c, 156 /* CONNECTTIMEOUT_MS */, to_ms(r->f_connect_timeout));
    if (r->f_timeout == INT64_MAX) { /* net.fetch: give up after 30 s without data */
        curl.setopt(c, 19 /* LOW_SPEED_LIMIT */, 1L);
        curl.setopt(c, 20 /* LOW_SPEED_TIME */, 30L);
    }
    if (r->f_insecure) {
        curl.setopt(c, 64 /* SSL_VERIFYPEER */, 0L);
        curl.setopt(c, 81 /* SSL_VERIFYHOST */, 0L);
    }
    int rc = why ? 0 : curl_perform(c);
    if (!why && rc == 0) {
        char *s = NULL;
        curl.getinfo(c, 0x200002 /* RESPONSE_CODE */, &x->status);
        curl.getinfo(c, 0x200000 + 46 /* HTTP_VERSION */, &x->version);
        curl.getinfo(c, 0x200000 + 40 /* PRIMARY_PORT */, &x->port);
        if (curl.getinfo(c, 0x100000 + 32 /* PRIMARY_IP */, &s) == 0 && s) snprintf(x->ip, sizeof x->ip, "%s", s);
        s = NULL;
        if (curl.getinfo(c, 0x100000 + 31 /* REDIRECT_URL */, &s) == 0 && s) x->next = strdup(s);
        curl.getinfo(c, 0x600000 + 51 /* NAMELOOKUP_TIME_T */, &x->dns);
        curl.getinfo(c, 0x600000 + 52 /* CONNECT_TIME_T */, &x->connect);
        curl.getinfo(c, 0x600000 + 56 /* APPCONNECT_TIME_T */, &x->tls);
        curl.getinfo(c, 0x600000 + 54 /* STARTTRANSFER_TIME_T */, &x->first);
        curl.getinfo(c, 0x600000 + 50 /* TOTAL_TIME_T */, &x->total);
    } else if (!why) {
        why = x->body.too_big ? "the response is larger than max_bytes" : curl.strerror(rc);
    }
    curl.cleanup(c);
    curl.slist_free(list);
    return why;
}

/* Parse `url`, fill `what` ("host:port"), and return a URL rebuilt from the
 * checked parts, so curl can't read a different host out of it. NULL if bad. */
static char *checked_url(const char *url, char *what, size_t wn, char *host, int64_t *port) {
    int tls;
    const char *rest = parse_url(url, &tls, host, port);
    if (!rest) return NULL;
    snprintf(what, wn, "%s:%lld", host, (long long)*port);
    size_t n = strlen(rest) + wn + 16;
    char *safe = malloc(n);
    if (safe) snprintf(safe, n, "%s://%s%s%s", tls ? "https" : "http", what, *rest == '/' ? "" : "/", rest);
    return safe;
}

static rt_headers parse_headers(const char *p, size_t len) {
    const char *end = p + len;
    int64_t lines = 0;
    for (const char *q = p; q < end; q++) lines += *q == '\n';
    rt_headers h = {rt_alloc((lines + 1) * (int64_t)sizeof(rt_header)), 0};
    while (p < end) {
        const char *nl = memchr(p, '\n', (size_t)(end - p));
        const char *stop = nl ? nl : end, *colon = memchr(p, ':', (size_t)(stop - p));
        if ((*p == ' ' || *p == '\t') && h.len > 0) {
            /* An old way to continue the previous value on a new line. */
            rt_str *v = &h.ptr[h.len - 1].f_value, more = rt_str_trim((rt_str){p, stop - p});
            *v = rt_str_concat(3, (rt_str[]){*v, RT_STR(" ", 1), more});
        } else if (colon && is_token((rt_str){p, colon - p})) { /* not the status line */
            rt_str v = rt_str_trim((rt_str){colon + 1, stop - colon - 1});
            h.ptr[h.len++] = (rt_header){copy_out(p, colon - p), copy_out(v.ptr, v.len)};
        }
        p = stop + 1;
    }
    return h;
}

/* A request, following up to `max_redirects` redirects. Every hop needs the
 * capability. Returns NULL and the last exchange, or why it failed. */
static const char *http_run(const rt_request *r, const rt_caps *caps, rt_at line, exchange *x, char **final_url, char *what,
                            size_t wn, rt_error *err) {
    char host[254], first_origin[300] = "", method[32];
    static const char done[] = "";
    int64_t port, deadline = deadline_after(r->f_timeout);
    if (has_nul(r->f_url)) rt_crash("URL contains a NUL byte", line);
    if (!is_token(r->f_method) || r->f_method.len >= (int64_t)sizeof method) {
        *err = error_text("bad HTTP method%s%s", "", "");
        return done;
    }
    for (int64_t i = 0; i < r->f_headers.len; i++) {
        rt_str v = r->f_headers.ptr[i].f_value;
        int bad = !is_token(r->f_headers.ptr[i].f_name) || has_nul(v);
        for (int64_t k = 0; k < v.len; k++) bad |= v.ptr[k] == '\r' || v.ptr[k] == '\n';
        if (bad) {
            *err = quoted_error("bad header ", r->f_headers.ptr[i].f_name, "");
            return done;
        }
    }
    if (r->f_max_bytes < 0) rt_crash("max_bytes can't be negative", line);
    snprintf(method, sizeof method, "%.*s", (int)r->f_method.len, r->f_method.ptr);
    char *given = cstr(r->f_url), *url = checked_url(given, what, wn, host, &port);
    if (!url) {
        *err = error_text("bad URL: %s%s", given, "");
        free(given);
        return done;
    }
    free(given);
    require(caps, RT_CAP_NET, what, host, port, line);
    int with_body = r->f_body.len > 0 || strcmp(method, "POST") == 0 || strcmp(method, "PUT") == 0 || strcmp(method, "PATCH") == 0;
    snprintf(first_origin, sizeof first_origin, "%.5s%s", url, what); /* scheme, host and port */
    for (int64_t hops = 0;; hops++) {
        char origin[300];
        snprintf(origin, sizeof origin, "%.5s%s", url, what);
        const char *why = http_once(r, url, method, with_body, strcmp(origin, first_origin) == 0, deadline, x);
        if (rt_is_cancelled()) {
            free(url);
            exchange_free(x);
            rt_cancelled();
        }
        int moved = !why && x->next && x->status >= 300 && x->status < 400;
        if (why || !moved || r->f_max_redirects <= 0) {
            *final_url = url;
            return why;
        }
        if (hops >= r->f_max_redirects) {
            *final_url = url;
            return "too many redirects";
        }
        /* As browsers do: 303 always becomes GET, 301 and 302 do for POST. */
        if (x->status == 303 ? strcmp(method, "HEAD") != 0 : x->status <= 302 && strcmp(method, "POST") == 0) {
            strcpy(method, "GET");
            with_body = 0;
        }
        char from[300];
        snprintf(from, sizeof from, "%s", what);
        char *next = checked_url(x->next, what, wn, host, &port);
        free(url);
        url = next;
        /* The server picked this host, so it's an error and not a crash. */
        if (!next || !allowed(caps, RT_CAP_NET, what, host, port)) {
            if (next) *err = error_text("%s redirected to %s, which needs a `net` capability", from, what);
            else *err = error_text("%s redirected to a bad URL%s", from, "");
            free(url);
            return done;
        }
        exchange_free(x);
    }
}

int rt_net_request(rt_request req, rt_response *out, rt_error *err, const rt_caps *caps, rt_at line) {
    exchange *x = calloc(1, sizeof *x);
    if (!x) rt_crash("out of memory", line);
    char what[300] = "", *url = NULL;
    const char *why = http_run(&req, caps, line, x, &url, what, sizeof what, err);
    if (why) {
        if (*why) *err = error_text("request to %s failed: %s", what, why);
        free(url);
        exchange_free(x);
        free(x);
        return 1;
    }
    const char *v = x->version == 1 ? "1.0" : x->version == 2 ? "1.1" : x->version == 3 ? "2" : x->version >= 30 ? "3" : "";
    rt_str body = copy_out(x->body.buf ? x->body.buf : "", (int64_t)x->body.len);
    out->f_status = x->status;
    out->f_version = copy_out(v, (int64_t)strlen(v));
    out->f_headers = parse_headers(x->head.buf ? x->head.buf : "", x->head.len);
    out->f_body = (rt_bytes){(uint8_t *)body.ptr, body.len};
    out->f_url = copy_out(url, (int64_t)strlen(url));
    out->f_remote = (rt_addr){copy_out(x->ip, (int64_t)strlen(x->ip)), x->port};
    /* curl counts from the start; report each phase by itself. */
    out->f_timing = (rt_timing){x->dns * 1000, (x->connect > x->dns ? x->connect - x->dns : 0) * 1000,
                                (x->tls > x->connect ? x->tls - x->connect : 0) * 1000, x->first * 1000, x->total * 1000};
    free(url);
    exchange_free(x);
    free(x);
    return 0;
}

int rt_net_fetch(rt_str url_s, rt_str *out, rt_error *err, const rt_caps *caps, rt_at line) {
    rt_request r = {.f_url = url_s, .f_method = RT_STR("GET", 3), .f_timeout = INT64_MAX,
                    .f_connect_timeout = 30000000000LL, .f_max_bytes = INT64_MAX};
    exchange *x = calloc(1, sizeof *x);
    if (!x) rt_crash("out of memory", line);
    char what[300] = "", *url = NULL;
    const char *why = http_run(&r, caps, line, x, &url, what, sizeof what, err);
    int failed = 1;
    if (why) {
        if (*why) *err = error_text("cannot fetch %s: %s", what, why);
    } else if (x->status < 200 || x->status >= 300) {
        char code[64];
        snprintf(code, sizeof code, "%ld%s", x->status,
                 x->status >= 300 && x->status < 400 ? " (redirects are not followed)" : "");
        *err = error_text("%s answered HTTP %s", what, code);
    } else {
        *out = copy_out(x->body.buf ? x->body.buf : "", (int64_t)x->body.len);
        failed = 0;
    }
    free(url);
    exchange_free(x);
    free(x);
    return failed;
}

/* ---------- bytes, headers, durations ---------- */

int rt_str_bytes(rt_str s, rt_bytes *out, rt_error *err, rt_at line) {
    (void)err, (void)line;
    *out = (rt_bytes){(uint8_t *)s.ptr, s.len}; /* shared: values never change */
    return 0;
}

/* Length of the UTF-8 character at `p` (`left` bytes follow), 0 if invalid. */
static int utf8_len(const uint8_t *p, int64_t left) {
    uint8_t c = p[0];
    int n = c < 0x80 ? 1 : c >= 0xC2 && c < 0xE0 ? 2 : (c & 0xF0) == 0xE0 ? 3 : c >= 0xF0 && c < 0xF5 ? 4 : 0;
    if (n > left) return 0;
    for (int k = 1; k < n; k++) {
        if ((p[k] & 0xC0) != 0x80) return 0;
    }
    /* Overlong forms, surrogates, and beyond U+10FFFF. */
    if (n == 3 && ((c == 0xE0 && p[1] < 0xA0) || (c == 0xED && p[1] >= 0xA0))) return 0;
    if (n == 4 && ((c == 0xF0 && p[1] < 0x90) || (c == 0xF4 && p[1] >= 0x90))) return 0;
    return n;
}

int rt_bytes_text(rt_bytes b, rt_str *out, rt_error *err, rt_at line) {
    (void)line;
    for (int64_t i = 0; i < b.len;) {
        int n = utf8_len(b.ptr + i, b.len - i);
        if (!n) {
            char at[32];
            snprintf(at, sizeof at, "%lld", (long long)i);
            *err = error_text("not valid UTF-8 at byte %s%s", at, "");
            return 1;
        }
        i += n;
    }
    *out = (rt_str){(const char *)b.ptr, b.len};
    return 0;
}

int rt_bytes_hex(rt_bytes b, rt_str *out, rt_error *err, rt_at line) {
    (void)err, (void)line;
    static const char digits[] = "0123456789abcdef";
    char *p = rt_alloc(b.len * 2);
    for (int64_t i = 0; i < b.len; i++) {
        p[2 * i] = digits[b.ptr[i] >> 4];
        p[2 * i + 1] = digits[b.ptr[i] & 15];
    }
    *out = (rt_str){p, b.len * 2};
    return 0;
}

/* Header names ignore case. The first match wins. */
int rt_headers_get(rt_headers h, rt_str name, rt_str *out, rt_error *err, rt_at line) {
    (void)err, (void)line;
    for (int64_t i = 0; i < h.len; i++) {
        rt_str n = h.ptr[i].f_name;
        if (n.len == name.len && strncasecmp(n.ptr, name.ptr, (size_t)n.len) == 0) {
            *out = h.ptr[i].f_value;
            return 0;
        }
    }
    return 2;
}

int rt_duration_ms(int64_t ns, int64_t *out, rt_error *err, rt_at line) {
    (void)err, (void)line;
    *out = ns / 1000000;
    return 0;
}

int rt_duration_us(int64_t ns, int64_t *out, rt_error *err, rt_at line) {
    (void)err, (void)line;
    *out = ns / 1000;
    return 0;
}
