/* std.net: ICMP probes (ping, traceroute) and network interfaces. Included
 * after net.inc.
 *
 * Probes use "ping sockets" (datagram ICMP), which need no special rights on
 * macOS, and on Linux when net.ipv4.ping_group_range covers the user; raw
 * sockets are the fallback. A router that drops a probe because its hop limit
 * ran out is reported on the socket itself on macOS, and through the socket's
 * error queue on Linux.
 */

#ifdef __linux__
/* From linux/errqueue.h, which isn't installed everywhere. */
typedef struct {
    uint32_t err;
    uint8_t origin, type, code, pad;
    uint32_t info, data;
} icmp_error;
#endif

static uint16_t icmp_sum(const uint8_t *p, size_t n) {
    uint32_t sum = 0;
    for (; n > 1; p += 2, n -= 2) sum += (uint32_t)(p[0] << 8 | p[1]);
    if (n) sum += (uint32_t)(p[0] << 8);
    while (sum >> 16) sum = (sum & 0xffff) + (sum >> 16);
    return (uint16_t)~sum;
}

typedef struct {
    int fd, v6, raw;
    uint8_t id[2], seq[2];
} probe;

enum { SAW_NOTHING = 0, SAW_REPLY, SAW_HOP, SAW_UNREACHABLE };

/* What an ICMP type means here. */
static int icmp_meaning(const probe *p, int type) {
    if (type == (p->v6 ? 129 : 0)) return SAW_REPLY;
    if (type == (p->v6 ? 3 : 11)) return SAW_HOP;
    if (type == (p->v6 ? 1 : 3)) return SAW_UNREACHABLE;
    return SAW_NOTHING;
}

/* Skip an IPv4 header if there is one. */
static size_t ip_header(const uint8_t *b, size_t n) {
    return n >= 20 && b[0] >> 4 == 4 ? (size_t)(b[0] & 15) * 4 : 0;
}

/* Read one packet; says what it means for this probe. */
static int probe_read(const probe *p, struct sockaddr_storage *from, socklen_t *fl, int64_t *ttl) {
    uint8_t b[2048];
    union {
        char buf[512];
        struct cmsghdr align;
    } ctl;
    struct iovec iov = {b, sizeof b};
    struct msghdr m = {0};
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_name = from;
    m.msg_namelen = sizeof *from;
    m.msg_control = ctl.buf;
    m.msg_controllen = sizeof ctl.buf;
#ifdef __linux__
    if (recvmsg(p->fd, &m, MSG_ERRQUEUE | MSG_DONTWAIT) >= 0) {
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
            if (!(c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_RECVERR) &&
                !(c->cmsg_level == IPPROTO_IPV6 && c->cmsg_type == IPV6_RECVERR))
                continue;
            icmp_error e;
            memcpy(&e, CMSG_DATA(c), sizeof e);
            if (e.origin != 2 && e.origin != 3) continue; /* not from the network */
            *fl = p->v6 ? sizeof(struct sockaddr_in6) : sizeof(struct sockaddr_in);
            memcpy(from, CMSG_DATA(c) + sizeof e, *fl);
            return icmp_meaning(p, e.type);
        }
        return SAW_NOTHING;
    }
    iov.iov_len = sizeof b;
    m.msg_namelen = sizeof *from;
    m.msg_controllen = sizeof ctl.buf;
#endif
    ssize_t got = recvmsg(p->fd, &m, MSG_DONTWAIT);
    if (got < 8) return SAW_NOTHING;
    *fl = m.msg_namelen;
    size_t n = (size_t)got, skip = p->v6 ? 0 : ip_header(b, n);
    if (skip) *ttl = b[8];
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&m); c; c = CMSG_NXTHDR(&m, c)) {
        int v = 0;
        int hop = c->cmsg_level == IPPROTO_IPV6 && c->cmsg_type == IPV6_HOPLIMIT;
#ifdef __linux__
        hop = hop || (c->cmsg_level == IPPROTO_IP && c->cmsg_type == IP_TTL);
#endif
        if (!hop) continue;
        memcpy(&v, CMSG_DATA(c), sizeof v);
        *ttl = v;
    }
    if (n < skip + 8) return SAW_NOTHING;
    const uint8_t *icmp = b + skip, *ours = icmp;
    int what = icmp_meaning(p, icmp[0]);
    if (what == SAW_HOP || what == SAW_UNREACHABLE) {
        /* Our packet comes back inside: IP header, then 8 bytes of ours. */
        size_t in = skip + 8, inner = p->v6 ? 40 : n > in ? ip_header(b + in, n - in) : 0;
        if (!inner || n < in + inner + 8) return SAW_NOTHING;
        ours = b + in + inner;
    }
    /* Linux ping sockets choose the id, and show a socket only its own. */
    int mine = memcmp(ours + 6, p->seq, 2) == 0;
#ifdef __linux__
    mine = mine && (!p->raw || memcmp(ours + 4, p->id, 2) == 0);
#else
    mine = mine && memcmp(ours + 4, p->id, 2) == 0;
#endif
    return mine ? what : SAW_NOTHING;
}

int rt_net_probe(rt_str host_s, int64_t ttl, int64_t size, int64_t timeout, rt_reply *out, rt_error *err, const rt_caps *caps,
                 rt_at line) {
    if (ttl < 1 || ttl > 255) rt_crash("ttl must be between 1 and 255", line);
    if (size < 0 || size > 65000) rt_crash("probe size must be between 0 and 65000", line);
    char *given = host_arg(host_s, err), host[254];
    if (!given) return 1;
    snprintf(host, sizeof host, "%s", given);
    free(given);
    require(caps, RT_CAP_NET, host, host, -1, line);
    struct addrinfo *res = NULL;
    if (resolve(host, 0, AF_UNSPEC, SOCK_DGRAM, 0, &res, host, err)) return 1;
    struct sockaddr_storage to;
    socklen_t tl = res->ai_addrlen;
    memcpy(&to, res->ai_addr, tl);
    freeaddrinfo(res);

    probe p = {0};
    p.v6 = to.ss_family == AF_INET6;
    int proto = p.v6 ? IPPROTO_ICMPV6 : IPPROTO_ICMP;
    p.fd = socket(to.ss_family, SOCK_DGRAM, proto);
    if (p.fd < 0) {
        p.fd = socket(to.ss_family, SOCK_RAW, proto);
        p.raw = 1;
    }
    if (p.fd < 0) {
        int denied = errno == EACCES || errno == EPERM || errno == EPROTONOSUPPORT;
        *err = error_text("cannot probe %s: %s", host,
                          denied ? "this user may not send ICMP (on Linux, see net.ipv4.ping_group_range)" : strerror(errno));
        return 1;
    }
    fcntl(p.fd, F_SETFD, FD_CLOEXEC);
    int hops = (int)ttl, on = 1;
    if (p.v6) {
        setsockopt(p.fd, IPPROTO_IPV6, IPV6_UNICAST_HOPS, &hops, sizeof hops);
        setsockopt(p.fd, IPPROTO_IPV6, IPV6_RECVHOPLIMIT, &on, sizeof on);
    } else {
        setsockopt(p.fd, IPPROTO_IP, IP_TTL, &hops, sizeof hops);
    }
#ifdef __linux__
    setsockopt(p.fd, p.v6 ? IPPROTO_IPV6 : IPPROTO_IP, p.v6 ? IPV6_RECVERR : IP_RECVERR, &on, sizeof on);
    if (!p.v6) setsockopt(p.fd, IPPROTO_IP, IP_RECVTTL, &on, sizeof on);
#endif
    static atomic_uint counter;
    unsigned k = atomic_fetch_add(&counter, 1), id = (unsigned)getpid() ^ (k >> 16);
    p.id[0] = (uint8_t)(id >> 8), p.id[1] = (uint8_t)id;
    p.seq[0] = (uint8_t)(k >> 8), p.seq[1] = (uint8_t)k;
    size_t n = (size_t)size + 8;
    uint8_t *pkt = rt_alloc((int64_t)n);
    memset(pkt, 0, n);
    pkt[0] = p.v6 ? 128 : 8;
    memcpy(pkt + 4, p.id, 2);
    memcpy(pkt + 6, p.seq, 2);
    for (size_t i = 8; i < n; i++) pkt[i] = (uint8_t)i;
    if (!p.v6) {
        uint16_t sum = icmp_sum(pkt, n);
        pkt[2] = (uint8_t)(sum >> 8), pkt[3] = (uint8_t)sum;
    }
    int64_t deadline = deadline_after(timeout), sent = now_ns();
    int saw = SAW_NOTHING, w = WAIT_READY, sendfail = 0;
    struct sockaddr_storage from;
    socklen_t fl = sizeof from;
    int64_t got_ttl = 0, took = 0;
    if (sendto(p.fd, pkt, n, 0, (struct sockaddr *)&to, tl) < 0) sendfail = errno;
    while (!sendfail && saw == SAW_NOTHING) {
        w = wait_fd(p.fd, NULL, POLLIN, deadline);
        took = now_ns() - sent;
        if (w != WAIT_READY) break;
        saw = probe_read(&p, &from, &fl, &got_ttl);
        if (saw == SAW_NOTHING && now_ns() >= deadline) {
            w = WAIT_TIMEOUT;
            break;
        }
    }
    close(p.fd);
    if (w == WAIT_CANCELLED) rt_cancelled();
    if (sendfail) {
        *err = error_text("cannot probe %s: %s", host, strerror(sendfail));
        return 1;
    }
    if (saw == SAW_NOTHING) return 2;
    rt_str ip = addr_of(&from, fl).f_ip;
    if (saw == SAW_UNREACHABLE) {
        char by[100];
        snprintf(by, sizeof by, "unreachable, says %.*s", (int)(ip.len > 60 ? 60 : ip.len), ip.ptr);
        *err = error_text("%s is %s", host, by);
        return 1;
    }
    *out = (rt_reply){ip, saw == SAW_REPLY, got_ttl, took};
    return 0;
}

int rt_net_ping(rt_str host, int64_t timeout, rt_reply *out, rt_error *err, const rt_caps *caps, rt_at line) {
    int tag = rt_net_probe(host, 64, 56, timeout, out, err, caps, line);
    char name[260];
    snprintf(name, sizeof name, "%.*s", (int)(host.len > 253 ? 253 : host.len), host.ptr);
    if (tag == 2) *err = error_text("no answer from %s: %s", name, "timed out");
    if (tag == 0 && !out->f_reached) {
        *err = error_text("no answer from %s: %s", name, "too many hops away");
        return 1;
    }
    return tag ? 1 : 0;
}

/* ---------- interfaces ---------- */

static int64_t prefix_length(const struct sockaddr *mask, int family) {
    if (!mask) return family == AF_INET6 ? 128 : 32;
    const uint8_t *b = family == AF_INET6 ? (const uint8_t *)&((const struct sockaddr_in6 *)mask)->sin6_addr
                                          : (const uint8_t *)&((const struct sockaddr_in *)mask)->sin_addr;
    int64_t bits = 0;
    for (int i = 0; i < (family == AF_INET6 ? 16 : 4); i++) bits += __builtin_popcount(b[i]);
    return bits;
}

int rt_net_interfaces(rt_interfaces *out, rt_error *err, const rt_caps *caps, rt_at line) {
    (void)caps, (void)line; /* the compiler checks for some `net` capability */
    struct ifaddrs *all;
    if (getifaddrs(&all) != 0) {
        *err = error_text("cannot list interfaces: %s%s", strerror(errno), "");
        return 1;
    }
    int64_t n = 0;
    for (struct ifaddrs *a = all; a; a = a->ifa_next) n++;
    out->ptr = rt_alloc(n * (int64_t)sizeof(rt_interface));
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    for (struct ifaddrs *a = all; a; a = a->ifa_next) {
        int64_t i = 0, len = (int64_t)strlen(a->ifa_name);
        while (i < out->len && !rt_str_eq(out->ptr[i].f_name, (rt_str){a->ifa_name, len})) i++;
        rt_interface *f = &out->ptr[i];
        if (i == out->len) {
            out->len++;
            memset(f, 0, sizeof *f);
            f->f_name = copy_out(a->ifa_name, len);
            f->f_up = (a->ifa_flags & IFF_UP) && (a->ifa_flags & IFF_RUNNING);
            f->f_loopback = (a->ifa_flags & IFF_LOOPBACK) != 0;
            f->f_mac = RT_STR("", 0);
            f->f_addrs.ptr = rt_alloc(n * (int64_t)sizeof(rt_ifaddr));
            struct ifreq r;
            memset(&r, 0, sizeof r);
            snprintf(r.ifr_name, sizeof r.ifr_name, "%s", a->ifa_name);
            if (s >= 0 && ioctl(s, SIOCGIFMTU, &r) == 0) f->f_mtu = r.ifr_mtu;
        }
        if (!a->ifa_addr) continue;
        int family = a->ifa_addr->sa_family;
        if (family == AF_INET || family == AF_INET6) {
            struct sockaddr_storage ss;
            socklen_t sl = family == AF_INET6 ? sizeof(struct sockaddr_in6) : sizeof(struct sockaddr_in);
            memset(&ss, 0, sizeof ss);
            memcpy(&ss, a->ifa_addr, sl);
            f->f_addrs.ptr[f->f_addrs.len++] = (rt_ifaddr){addr_of(&ss, sl).f_ip, prefix_length(a->ifa_netmask, family)};
            continue;
        }
        const uint8_t *mac = NULL;
#ifdef __linux__
        const struct sockaddr_ll *l = (const struct sockaddr_ll *)(const void *)a->ifa_addr;
        if (family == AF_PACKET && l->sll_halen == 6) mac = l->sll_addr;
#else
        const struct sockaddr_dl *l = (const struct sockaddr_dl *)(const void *)a->ifa_addr;
        if (family == AF_LINK && l->sdl_alen == 6) mac = (const uint8_t *)LLADDR(l);
#endif
        /* macOS gives programs 02:00:00:00:00:00 in place of the real one. */
        static const uint8_t zero[6], hidden[6] = {2};
        if (mac && memcmp(mac, zero, 6) != 0 && memcmp(mac, hidden, 6) != 0) {
            char text[24];
            int tn = snprintf(text, sizeof text, "%02x:%02x:%02x:%02x:%02x:%02x", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
            f->f_mac = copy_out(text, tn);
        }
    }
    if (s >= 0) close(s);
    freeifaddrs(all);
    return 0;
}
