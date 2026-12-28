/* Routine runtime: linked into every compiled program. */
#ifndef ROUTINE_RT_H
#define ROUTINE_RT_H

#include <stdatomic.h>
#include <stdbool.h>
#include <math.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

typedef struct {
    const char *ptr;
    int64_t len;
} rt_str;

#define RT_STR(lit, n) ((rt_str){(lit), (n)})

/* Where the program is. Every routine gets a pointer to the frame of its
 * caller, which holds the line of the call. So the calls that led somewhere can
 * be read at any time, and keeping track costs two stores per call. Lines are
 * unique in the whole program, so a line also says which routine it is in. */
typedef struct rt_frame {
    const struct rt_frame *up;
    int line;
    int spawned; /* RT_IN_... */
} rt_frame;
/* The call is a line of a `spawn` block, or inside an inline routine. */
enum { RT_IN_SPAWN = 1, RT_IN_CLOSURE = 2, RT_IN_START = 3 };
typedef struct {
    const rt_frame *up;
    int line;
} rt_at;
#define RT_AT(n) ((rt_at){_up, (n)})
#define RT_NOWHERE ((rt_at){NULL, 0})
/* For a call on line n: the caller's frame, `_fr`, brought up to date. */
#define RT_CALL(n) (_fr.line = (n), (const rt_frame *)&_fr)

/* The calls that led to an error or a crash, innermost first. */
typedef struct {
    int line; /* 0: `times` steps were left out (-1: an unknown number) */
    int times, spawned;
} rt_step;
typedef struct {
    int n;
    rt_step steps[];
} rt_trace;
const rt_trace *rt_trace_here(rt_at at);
const rt_trace *rt_trace_copy(const rt_trace *t);
rt_str rt_trace_text(const rt_trace *t);

/* The `error` type. */
typedef struct {
    rt_str msg;
    const rt_trace *trace;
} rt_error;

/* A routine value: function pointer, captured environment (or NULL), and a
 * function that deep-copies the environment into the current arena (or NULL). */
typedef struct {
    void (*fn)(void);
    void *env;
    void *(*copy)(void *env);
} rt_fn;

/* Per-routine memory (decision 5): a chain of chunks, freed all at once. */
typedef struct rt_chunk rt_chunk;
typedef struct rt_grower rt_grower;
typedef struct rt_arena {
    rt_chunk *chunks;
    char *ptr;
    int64_t left;
    int64_t next_size;
    /* For memory accounting: the task whose memory this is (set on first
     * use; RT_NO_OWNER for inbox messages, which outlive their sender). */
    void *owner;
    int64_t bytes, limit; /* held now; when a loop should tidy up */
    /* Arenas of running loops hang off the arena around them, so they are
     * freed with it when a crash skips the loop's own clean-up. */
    struct rt_arena *parent, *kids, *prev, *next;
    /* Long texts that may be extended in place (see rt_str_concat). */
    rt_grower *growers;
    int64_t grown;
    atomic_int nsock; /* sockets it owns: closing them is skipped at 0 */
} rt_arena;
#define RT_NO_OWNER ((void *)-1)

/* One subroutine in a `spawn` block. Lives on the spawning routine's stack.
 * `run` returns 1 when the routine returned an error value. */
typedef struct rt_group rt_group;
typedef struct rt_task {
    int (*run)(void *args);
    void *args;
    rt_group *group;
    atomic_int state; /* pending, running, done: claimed by whoever flips it first */
    atomic_int glock; /* guards `groups` (a spin lock: held very briefly) */
    atomic_int cancel;
    int crashed;
    int errored;
    const char *crash_kind;
    int crash_line;
    rt_trace *trace; /* of the crash; freed with the task */
    /* Supervision (decision 3). */
    int policy;
    int64_t max_restarts;
    int64_t backoff_min, backoff_max;
    atomic_int restarts;
    /* Live-tree registry (running tasks, per worker) and start time. */
    struct rt_task *reg_prev, *reg_next;
    void *reg_home;
    int64_t started_ns;
    /* `spawn` groups this task is currently waiting on (for cancellation). */
    rt_group *groups;
    /* Routine name, for profiling and `routine doc`. */
    const char *name;
    /* Bytes held now, and the most ever held (all its arenas, incl. scratch). */
    _Atomic int64_t live_bytes, peak_bytes;
    /* The result may hold a socket: leave those open for the parent. */
    int keep_sockets;
    atomic_int nsock; /* sockets it owns */
    /* Where it is parked, so stopping it can wake it. */
    _Atomic(struct rt_cont *) parked;
    rt_arena arena;
} rt_task;

struct rt_group {
    rt_task *tasks;
    int n;
    atomic_int remaining; /* tasks not done */
    atomic_int left;      /* tasks that haven't finished touching the group */
    int first_mode;
    atomic_int winner;
    rt_task *owner;
    rt_group *next_group;
    _Atomic(struct rt_cont *) waiter; /* the owner, parked at the closing brace */
    /* The owner's trace, kept before it parks: its stack may be reused then. */
    rt_step *snap;
    int snap_n;
    /* `start`: one task the owner doesn't wait for at once. */
    int detached;
    rt_group *next_started;
    struct rt_msg *msg; /* its arguments, apart from the owner's memory */
};

/* The subroutines a routine started with `start`. It waits for them before it
 * returns (rt_started_wait); finished ones are freed as it starts more. */
typedef struct {
    rt_group *list;
} rt_started;

/* The frame a spawned call starts from: its line in the parent, and the group,
 * whose owner's frames come next in a trace. First in every spawn's arguments. */
typedef struct {
    rt_frame at;
    rt_group *group;
} rt_spawn_frame;

enum { RT_NEVER = 0, RT_ON_ERROR = 1, RT_ALWAYS = 2 };

/* A spawn block of n lines, with its tasks. rt_group_free frees it. */
rt_group *rt_group_new(int n);
/* `start`: run(args) as a subroutine of the current routine, which goes on.
 * `args` lives in `msg`; run copies what it needs into its own memory. */
void rt_start(rt_started *st, const char *name, int (*run)(void *), void *args, struct rt_msg *msg, int policy, int64_t max,
              int64_t backoff_min, int64_t backoff_max);
void rt_started_wait(rt_started *st);
/* Runs the program's `main` as the first routine; returns the exit code. */
int rt_run_main(int (*fn)(void));
/* Once per 1024 loop passes: stops if stopped, and lets others run. */
void rt_loop_tick(void);
/* Supervision for task i; call before rt_spawn. */
void rt_set_restart(rt_group *g, int i, int policy, int64_t max, int64_t backoff_min, int64_t backoff_max);
void rt_set_name(rt_group *g, int i, const char *name);
/* Start task i of the group. */
void rt_spawn(rt_group *g, int i, int (*run)(void *), void *args);
/* Wait for every task (the closing brace of `spawn`). */
void rt_wait(rt_group *g);
/* `spawn first`: wait for the first success, stop the rest. Returns the
 * winner's index, or -1 when every task failed. */
int rt_wait_first(rt_group *g);
/* Free the memory of every task in the group. */
void rt_group_free(rt_group *g);
/* The error value a `catch` sees for a crashed subroutine. */
/* Lines count on from file to file: line 3 of file 2 is 2 * RT_FILE_LINES + 3.
 * The program defines the names of its files (none if it has only one). */
#define RT_FILE_LINES (1 << 20)
typedef struct {
    const char *const *names;
    int count;
} rt_file_names;
extern const rt_file_names rt_files;

/* Where routines and types start, by line. */
typedef struct {
    int line;
    const char *name;
} rt_place;
extern const rt_place rt_places[];
extern const int rt_place_count;

rt_error rt_crash_error(const rt_task *t);
/* A crash goes on up the tree. */
_Noreturn void rt_crash_again(const char *kind, int line, const rt_trace *trace);

rt_str rt_str_copy(rt_str s);
rt_str rt_str_from_duration(int64_t ns);

/* Arenas: swap the current one (returns the previous), free one. */
rt_arena *rt_arena_swap(rt_arena *a);
void rt_arena_free(rt_arena *a);

/* Cancellation: a stopped subroutine unwinds at its next loop pass or wait. */
extern _Thread_local atomic_int *rt_cancel_flag;
_Noreturn void rt_cancelled(void);
static inline int rt_is_cancelled(void) {
    return rt_cancel_flag && atomic_load_explicit(rt_cancel_flag, memory_order_relaxed);
}
static inline void rt_check_cancel(void) {
    if (rt_is_cancelled()) rt_cancelled();
}

/* Loop memory (decision 5). An inbox loop or `for { }` allocates from its own
 * arena. When that has grown enough, the pass ends by copying what outer
 * variables still hold into a fresh arena and freeing the old one. */
rt_arena *rt_loop_arena(rt_arena *outer);
void rt_loop_free(rt_arena *a);
/* `fresh` takes over from `old`, which is freed. */
rt_arena *rt_loop_renew(rt_arena *old, rt_arena *fresh);
extern atomic_int rt_live_sockets;
void rt_close_sockets_of(rt_arena *a);
/* End of a pass: closes its sockets; 1 when it's time to tidy up. */
static inline int rt_pass_end(rt_arena *a) {
    if (atomic_load_explicit(&rt_live_sockets, memory_order_relaxed) > 0) rt_close_sockets_of(a);
    return a->bytes > a->limit;
}
/* Sockets copied from now on belong to `home` instead of the current arena. */
void rt_sock_home(rt_arena *home);

/* Inboxes: bounded queues between routines. Each message carries its own
 * arena, so it outlives the sender; the receiver copies it out. */
typedef struct rt_msg {
    struct rt_msg *next;
    rt_arena arena;
    void *val;
} rt_msg;

typedef struct rt_inbox {
    int64_t cap, count;
    rt_msg *head, *tail;
    int closed;
    void *receivers, *senders; /* parked routines (rt.c) */
} rt_inbox;

rt_inbox *rt_inbox_new(int64_t cap, rt_at line);
rt_msg *rt_msg_new(void);
void rt_msg_free(rt_msg *m);
/* Waits while the inbox is full. Crashes if it is closed. */
void rt_inbox_send(rt_inbox *ib, rt_msg *m, rt_at line);
/* Waits for a message. NULL when the inbox is closed and empty. */
rt_msg *rt_inbox_recv(rt_inbox *ib);
void rt_inbox_close(rt_inbox *ib);
/* `first { }`: waits until one inbox has a message (or is closed and empty)
 * or the timeout passes. Returns the inbox index, or -1 on timeout.
 * timeout_ns < 0 means no timeout. */
int rt_first(rt_inbox **ibs, int n, int64_t timeout_ns, rt_msg **out);
void rt_sleep(int64_t ns);

/* Capabilities (decision 11). n == -1 means `all`. A NULL pattern means any. */
enum { RT_CAP_FS_READ = 1, RT_CAP_FS_WRITE, RT_CAP_NET, RT_CAP_PROC, RT_CAP_ENV, RT_CAP_NET_LISTEN };
typedef struct {
    int kind;
    const char *pattern;
} rt_cap;
typedef struct {
    int n;
    const rt_cap *caps;
} rt_caps;

/* Same layout as the compiler's `[]str`. */
typedef struct {
    rt_str *ptr;
    int64_t len;
} rt_strs;

/* Standard library. Functions returning int give 1 on error (filling *err).
 * A use outside the capabilities crashes with `capability denied`. */
int rt_fs_read(rt_str path, rt_str *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_fs_size(rt_str path, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line);
/* rt_fs_read_at is with the other routines on rt_bytes, below. */
int rt_fs_write(rt_str path, rt_str data, rt_error *err, const rt_caps *caps, rt_at line);
int rt_fs_remove(rt_str path, rt_error *err, const rt_caps *caps, rt_at line);
bool rt_fs_exists(rt_str path, const rt_caps *caps, rt_at line);
int rt_fs_list(rt_str path, rt_strs *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_get(rt_str host, int64_t port, rt_str path, rt_str *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_fetch(rt_str url, rt_str *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_proc_run(rt_str cmd, rt_strs args, rt_str *out, rt_error *err, const rt_caps *caps, rt_at line);
/* Returns 1 when the variable is set. */
int rt_env_get(rt_str name, rt_str *out, const rt_caps *caps, rt_at line);
rt_strs rt_env_args(void);

/* `xs.push(x)`: returns a buffer with room for item `len` (the caller writes
 * it). Appends in place when the buffer has room and nobody appended after
 * `len` yet; otherwise copies into a buffer twice the size. */
void *rt_list_grow(void *ptr, int64_t len, int64_t cap, int64_t more, int64_t elem, int64_t *new_cap);

/* std.net (net.inc). Every function returns the result's tag: 0 value,
 * 1 error (*err filled), 2 none. Struct fields match netlib.rs's PRELUDE.
 * A socket is an id into a table, 0 is never valid. */
typedef struct {
    uint8_t *ptr;
    int64_t len;
} rt_bytes;
typedef struct {
    rt_str f_ip;
    int64_t f_port;
} rt_addr;
typedef struct {
    rt_addr f_from;
    rt_bytes f_data;
} rt_packet;
typedef struct {
    rt_str f_name, f_value;
} rt_header;
typedef struct {
    rt_header *ptr;
    int64_t len;
} rt_headers;
typedef struct {
    rt_str f_url, f_method;
    rt_headers f_headers;
    rt_bytes f_body;
    int64_t f_timeout, f_connect_timeout, f_max_bytes, f_max_redirects;
    bool f_insecure;
} rt_request;
typedef struct {
    int64_t f_dns, f_connect, f_tls, f_first_byte, f_total;
} rt_timing;
typedef struct {
    int64_t f_status;
    rt_str f_version;
    rt_headers f_headers;
    rt_bytes f_body;
    rt_str f_url;
    rt_addr f_remote;
    rt_timing f_timing;
} rt_response;

typedef struct {
    rt_str f_ip;
    bool f_reached;
    int64_t f_ttl, f_time;
} rt_reply;
typedef struct {
    rt_str f_ip;
    int64_t f_prefix;
} rt_ifaddr;
typedef struct {
    rt_ifaddr *ptr;
    int64_t len;
} rt_ifaddrs;
typedef struct {
    rt_str f_name;
    bool f_up, f_loopback;
    int64_t f_mtu;
    rt_str f_mac;
    rt_ifaddrs f_addrs;
} rt_interface;
typedef struct {
    rt_interface *ptr;
    int64_t len;
} rt_interfaces;

int rt_net_ping(rt_str host, int64_t timeout, rt_reply *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_probe(rt_str host, int64_t ttl, int64_t size, int64_t timeout, rt_reply *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_interfaces(rt_interfaces *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_lookup(rt_str host, rt_strs *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_reverse(rt_str ip, rt_str *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_dial(rt_str host, int64_t port, int64_t timeout, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_dial_udp(rt_str host, int64_t port, int64_t timeout, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_dial_tls(rt_str host, int64_t port, int64_t timeout, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_listen(rt_str ip, int64_t port, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_listen_udp(rt_str ip, int64_t port, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_net_request(rt_request req, rt_response *out, rt_error *err, const rt_caps *caps, rt_at line);

int rt_sock_close(int64_t id, rt_error *err, rt_at line);
int rt_sock_local(int64_t id, rt_addr *out, rt_error *err, rt_at line);
int rt_sock_ttl(int64_t id, int64_t n, rt_error *err, rt_at line);
int rt_listener_accept(int64_t id, int64_t *out, rt_error *err, rt_at line);
int rt_conn_read(int64_t id, int64_t max, int64_t timeout, rt_bytes *out, rt_error *err, rt_at line);
int rt_conn_read_exact(int64_t id, int64_t n, int64_t timeout, rt_bytes *out, rt_error *err, rt_at line);
int rt_conn_read_until(int64_t id, rt_str delim, int64_t max, int64_t timeout, rt_bytes *out, rt_error *err, rt_at line);
int rt_conn_write(int64_t id, rt_bytes data, int64_t timeout, rt_error *err, rt_at line);
int rt_conn_finish(int64_t id, rt_error *err, rt_at line);
int rt_conn_peer(int64_t id, rt_addr *out, rt_error *err, rt_at line);
int rt_conn_nodelay(int64_t id, bool on, rt_error *err, rt_at line);
int rt_conn_keepalive(int64_t id, bool on, rt_error *err, rt_at line);
int rt_udp_send(int64_t id, rt_str host, int64_t port, rt_bytes data, rt_error *err, const rt_caps *caps, rt_at line);
int rt_udp_recv(int64_t id, int64_t max, int64_t timeout, rt_packet *out, rt_error *err, rt_at line);
int rt_udp_broadcast(int64_t id, bool on, rt_error *err, rt_at line);
/* Copying a value that holds a socket moves ownership with it. */
int64_t rt_sock_adopt(int64_t id);

int rt_fs_read_at(rt_str path, int64_t start, int64_t size, rt_bytes *out, rt_error *err, const rt_caps *caps, rt_at line);
int rt_str_bytes(rt_str s, rt_bytes *out, rt_error *err, rt_at line);
int rt_bytes_text(rt_bytes b, rt_str *out, rt_error *err, rt_at line);
int rt_bytes_hex(rt_bytes b, rt_str *out, rt_error *err, rt_at line);
int rt_headers_get(rt_headers h, rt_str name, rt_str *out, rt_error *err, rt_at line);
int rt_duration_ms(int64_t ns, int64_t *out, rt_error *err, rt_at line);
int rt_duration_us(int64_t ns, int64_t *out, rt_error *err, rt_at line);

/* std.json (json.inc). Readers return 1 on failure, with the reason in `p`;
 * the compiler generates one reader and one writer per type from these. */
typedef struct {
    const char *s;
    int64_t i, n, at; /* position, length, position of the error */
    int depth;
    char msg[160], path[256];
    const rt_frame *up; /* for default values */
} rt_json;
int rt_json_start(rt_json *p, rt_str text);
int rt_json_finish(rt_json *p);
rt_error rt_json_error(rt_json *p);
int rt_json_int(rt_json *p, __int128 lo, __int128 hi, const char *type, __int128 *out);
int rt_json_bool(rt_json *p, bool *out);
int rt_json_str(rt_json *p, rt_str *out);
int rt_json_null(rt_json *p); /* 1 if there was a null */
int rt_json_raw(rt_json *p, rt_str *out);
int rt_json_open(rt_json *p, char open);
/* At the next item of a list or object: 1 yes, 0 closed, -1 failed. */
int rt_json_more(rt_json *p, char close, int first);
int rt_json_key(rt_json *p, rt_str *out);
int rt_json_skip(rt_json *p);
void *rt_json_grow(void *items, int64_t n, int64_t *cap, int64_t elem);
/* These always return 1. */
int rt_json_bad_case(rt_json *p, rt_str got, rt_str type);
int rt_json_twice(rt_json *p, rt_str key);
int rt_json_missing(rt_json *p, rt_str key);
int rt_json_in_field(rt_json *p, rt_str key);
int rt_json_in_index(rt_json *p, int64_t i);

typedef struct {
    char *ptr;
    int64_t len, cap;
} rt_jbuf;
void rt_jbuf_add(rt_jbuf *b, rt_str s);
void rt_jbuf_quote(rt_jbuf *b, rt_str s);
void rt_jbuf_int(rt_jbuf *b, __int128 v);
void rt_jbuf_raw(rt_jbuf *b, rt_str text);
rt_str rt_jbuf_done(rt_jbuf *b);

/* Strings. */
rt_strs rt_str_split(rt_str s, rt_str sep, rt_at line);
rt_str rt_str_trim(rt_str s);
int64_t rt_str_find(rt_str s, rt_str sub); /* -1 when missing */
bool rt_str_starts_with(rt_str s, rt_str p);
bool rt_str_ends_with(rt_str s, rt_str p);
/* `i64("42")`: 1 on error (filling *err). */
int rt_parse_int(rt_str s, __int128 lo, __int128 hi, const char *type, __int128 *out, rt_error *err);
static inline rt_error rt_error_copy(rt_error e) {
    return (rt_error){rt_str_copy(e.msg), rt_trace_copy(e.trace)};
}
static inline rt_fn rt_fn_copy(rt_fn f) {
    if (f.copy) f.env = f.copy(f.env);
    return f;
}

/* Crashes print `crash: <kind> (line N)` to stderr and exit with code 101. */
_Noreturn void rt_crash(const char *kind, rt_at line);

void rt_init(int argc, char **argv);
void *rt_alloc(int64_t size);

void rt_io_out(rt_str s);
/* One line from stdin: 0, or 2 (`none`) at the end. */
int rt_io_in(rt_str *out, rt_error *err, rt_at line);
void rt_io_err(rt_str s);

rt_str rt_str_from_i64(int64_t v);
rt_str rt_str_from_u64(uint64_t v);
rt_str rt_str_from_bool(bool v);
rt_str rt_str_concat(int64_t n, const rt_str *parts);
bool rt_str_eq(rt_str a, rt_str b);

/* Error for a failed `checked(...)`: 1 overflow, 2 division by zero, 3 negative exponent. */
rt_error rt_arith_error(int code);
/* An error returned from `main`: prints `error: <msg>` to stderr. */
void rt_report_error(rt_error e);

static inline void rt_slice_check(int64_t lo, int64_t hi, int64_t len, rt_at line) {
    if (lo < 0 || hi > len || lo > hi) rt_crash("slice out of bounds", line);
}
/* Crash unless both ends of s[lo..hi] fall on UTF-8 character boundaries. */
static inline void rt_str_boundaries(rt_str s, int64_t lo, int64_t hi, rt_at line) {
    if ((lo < s.len && ((unsigned char)s.ptr[lo] & 0xC0) == 0x80) ||
        (hi < s.len && ((unsigned char)s.ptr[hi] & 0xC0) == 0x80))
        rt_crash("not a character boundary", line);
}

static inline int64_t rt_index(int64_t i, int64_t len, rt_at line) {
    if (i < 0 || i >= len) rt_crash("index out of bounds", line);
    return i;
}

#define RT_FAIL(f, code) \
    do {                 \
        if (!*(f)) *(f) = (code); \
    } while (0)

/* A plain function, so compilers don't warn about `unsigned < 0` inside the
 * macro below (it is only reached for signed types). */
static inline int rt_negative(int64_t v) {
    return v < 0;
}

/* Integer arithmetic in three modes (decision 8):
 *   rt_op_T   crash on overflow (default)
 *   rt_cop_T  inside checked(...): record the failure in *f
 *   rt_wop_T  inside wrap(...): wrap around */
#define RT_INT_OPS(T, N, MIN, SIGNED)                                                   \
    static inline T rt_add_##N(T a, T b, rt_at line) {                                    \
        T r;                                                                            \
        if (__builtin_add_overflow(a, b, &r)) rt_crash("overflow", line);               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_sub_##N(T a, T b, rt_at line) {                                    \
        T r;                                                                            \
        if (__builtin_sub_overflow(a, b, &r)) rt_crash("overflow", line);               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_mul_##N(T a, T b, rt_at line) {                                    \
        T r;                                                                            \
        if (__builtin_mul_overflow(a, b, &r)) rt_crash("overflow", line);               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_neg_##N(T a, rt_at line) {                                         \
        T r;                                                                            \
        if (__builtin_sub_overflow((T)0, a, &r)) rt_crash("overflow", line);            \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_div_##N(T a, T b, rt_at line) {                                    \
        if (b == 0) rt_crash("division by zero", line);                                 \
        if (SIGNED && a == (T)(MIN) && b == (T)-1) rt_crash("overflow", line);          \
        return (T)(a / b);                                                              \
    }                                                                                   \
    static inline T rt_mod_##N(T a, T b, rt_at line) {                                    \
        if (b == 0) rt_crash("division by zero", line);                                 \
        if (SIGNED && b == (T)-1) return 0;                                             \
        return (T)(a % b);                                                              \
    }                                                                                   \
    static inline T rt_pow_##N(T a, T b, rt_at line) {                                    \
        if (SIGNED && rt_negative((int64_t)b)) rt_crash("negative exponent", line);                    \
        T r = 1;                                                                        \
        while (b > 0) {                                                                 \
            if (b & 1) r = rt_mul_##N(r, a, line);                                      \
            b = (T)(b >> 1);                                                            \
            if (b > 0) a = rt_mul_##N(a, a, line);                                      \
        }                                                                               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_cadd_##N(T a, T b, int *f) {                                     \
        T r;                                                                            \
        if (__builtin_add_overflow(a, b, &r)) RT_FAIL(f, 1);                            \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_csub_##N(T a, T b, int *f) {                                     \
        T r;                                                                            \
        if (__builtin_sub_overflow(a, b, &r)) RT_FAIL(f, 1);                            \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_cmul_##N(T a, T b, int *f) {                                     \
        T r;                                                                            \
        if (__builtin_mul_overflow(a, b, &r)) RT_FAIL(f, 1);                            \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_cneg_##N(T a, int *f) {                                          \
        T r;                                                                            \
        if (__builtin_sub_overflow((T)0, a, &r)) RT_FAIL(f, 1);                         \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_cdiv_##N(T a, T b, int *f) {                                     \
        if (b == 0) {                                                                   \
            RT_FAIL(f, 2);                                                              \
            return 0;                                                                   \
        }                                                                               \
        if (SIGNED && a == (T)(MIN) && b == (T)-1) {                                    \
            RT_FAIL(f, 1);                                                              \
            return a;                                                                   \
        }                                                                               \
        return (T)(a / b);                                                              \
    }                                                                                   \
    static inline T rt_cmod_##N(T a, T b, int *f) {                                     \
        if (b == 0) {                                                                   \
            RT_FAIL(f, 2);                                                              \
            return 0;                                                                   \
        }                                                                               \
        if (SIGNED && b == (T)-1) return 0;                                             \
        return (T)(a % b);                                                              \
    }                                                                                   \
    static inline T rt_cpow_##N(T a, T b, int *f) {                                     \
        if (SIGNED && rt_negative((int64_t)b)) {                                                       \
            RT_FAIL(f, 3);                                                              \
            return 0;                                                                   \
        }                                                                               \
        T r = 1;                                                                        \
        while (b > 0) {                                                                 \
            if (b & 1) r = rt_cmul_##N(r, a, f);                                        \
            b = (T)(b >> 1);                                                            \
            if (b > 0) a = rt_cmul_##N(a, a, f);                                        \
        }                                                                               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_shl_##N(T a, int64_t n, rt_at line) {                              \
        if (n < 0 || n >= (int64_t)(sizeof(T) * 8)) rt_crash("shift out of range", line); \
        return (T)((uint64_t)a << n);                                                   \
    }                                                                                   \
    static inline T rt_shr_##N(T a, int64_t n, rt_at line) {                              \
        if (n < 0 || n >= (int64_t)(sizeof(T) * 8)) rt_crash("shift out of range", line); \
        return (T)(a >> n);                                                             \
    }                                                                                   \
    static inline T rt_wadd_##N(T a, T b, rt_at line) {                                   \
        (void)line;                                                                     \
        T r;                                                                            \
        __builtin_add_overflow(a, b, &r);                                               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_wsub_##N(T a, T b, rt_at line) {                                   \
        (void)line;                                                                     \
        T r;                                                                            \
        __builtin_sub_overflow(a, b, &r);                                               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_wmul_##N(T a, T b, rt_at line) {                                   \
        (void)line;                                                                     \
        T r;                                                                            \
        __builtin_mul_overflow(a, b, &r);                                               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_wneg_##N(T a, rt_at line) {                                        \
        (void)line;                                                                     \
        T r;                                                                            \
        __builtin_sub_overflow((T)0, a, &r);                                            \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_wdiv_##N(T a, T b, rt_at line) {                                   \
        if (b == 0) rt_crash("division by zero", line);                                 \
        if (SIGNED && a == (T)(MIN) && b == (T)-1) return a;                            \
        return (T)(a / b);                                                              \
    }                                                                                   \
    static inline T rt_wmod_##N(T a, T b, rt_at line) {                                   \
        if (b == 0) rt_crash("division by zero", line);                                 \
        if (SIGNED && b == (T)-1) return 0;                                             \
        return (T)(a % b);                                                              \
    }                                                                                   \
    static inline T rt_wpow_##N(T a, T b, rt_at line) {                                   \
        if (SIGNED && rt_negative((int64_t)b)) rt_crash("negative exponent", line);                    \
        T r = 1;                                                                        \
        while (b > 0) {                                                                 \
            if (b & 1) r = rt_wmul_##N(r, a, line);                                     \
            b = (T)(b >> 1);                                                            \
            if (b > 0) a = rt_wmul_##N(a, a, line);                                     \
        }                                                                               \
        return r;                                                                       \
    }

RT_INT_OPS(int8_t, i8, INT8_MIN, 1)
RT_INT_OPS(int16_t, i16, INT16_MIN, 1)
RT_INT_OPS(int32_t, i32, INT32_MIN, 1)
RT_INT_OPS(int64_t, i64, INT64_MIN, 1)
RT_INT_OPS(uint8_t, u8, 0, 0)
RT_INT_OPS(uint16_t, u16, 0, 0)
RT_INT_OPS(uint32_t, u32, 0, 0)
RT_INT_OPS(uint64_t, u64, 0, 0)

/* f64 is always a finite number: anything else crashes, or fails inside
 * checked(...). Codes as in rt_arith_error. */
static inline int rt_f64_bad(double r) {
    return isfinite(r) ? 0 : isnan(r) ? 4 : 1;
}
_Noreturn void rt_f64_crash(int code, rt_at line);
#define RT_F64_OP(N, EXPR, ZERO)                                        \
    static inline double rt_##N##_f64(double a, double b, rt_at line) {   \
        double r = EXPR;                                                \
        int bad = (ZERO) && b == 0 ? 2 : rt_f64_bad(r);                 \
        if (bad) rt_f64_crash(bad, line);                               \
        return r;                                                       \
    }                                                                   \
    static inline double rt_c##N##_f64(double a, double b, int *f) {    \
        double r = EXPR;                                                \
        int bad = (ZERO) && b == 0 ? 2 : rt_f64_bad(r);                 \
        if (!bad) return r;                                             \
        RT_FAIL(f, bad);                                                \
        return 0;                                                       \
    }
RT_F64_OP(add, a + b, 0)
RT_F64_OP(sub, a - b, 0)
RT_F64_OP(mul, a * b, 0)
RT_F64_OP(div, a / b, 1)
RT_F64_OP(mod, fmod(a, b), 1)
RT_F64_OP(pow, pow(a, b), 0)
static inline double rt_neg_f64(double a, rt_at line) {
    (void)line;
    return -a;
}
static inline double rt_cneg_f64(double a, int *f) {
    (void)f;
    return -a;
}
/* Drops the decimals; overflow if it doesn't fit lo..hi. */
__int128 rt_f64_to_int(double a, __int128 lo, __int128 hi, rt_at line);
__int128 rt_cf64_to_int(double a, __int128 lo, __int128 hi, int *f);
int rt_parse_f64(rt_str s, double *out, rt_error *err);
/* The shortest text that reads back as the same number. */
rt_str rt_str_from_f64(double v);
int rt_json_f64(rt_json *p, double *out);
int rt_f64_round(double a, double *out, rt_error *err, rt_at line);
int rt_f64_floor(double a, double *out, rt_error *err, rt_at line);
int rt_f64_ceil(double a, double *out, rt_error *err, rt_at line);
int rt_f64_abs(double a, double *out, rt_error *err, rt_at line);
int rt_f64_sqrt(double a, double *out, rt_error *err, rt_at line);
int rt_f64_fixed(double a, int64_t digits, rt_str *out, rt_error *err, rt_at line);

/* Maps (map.inc). Integer keys are {rt_int_mark, value}. */
typedef struct rt_mapbuf rt_mapbuf;
typedef struct {
    rt_mapbuf *buf;
    int64_t len;   /* how much of the buffer's log this map sees */
    int64_t count; /* keys in the map */
} rt_map;
extern const char rt_int_mark[1];
static inline rt_str rt_int_key(int64_t v) {
    return (rt_str){rt_int_mark, v};
}
rt_map rt_map_sized(int64_t count, int64_t vsize);
void *rt_map_find(rt_map m, rt_str key); /* the value, or NULL */
rt_map rt_map_put(rt_map m, rt_str key, const void *val, int64_t vsize); /* val NULL removes */
uint64_t rt_map_hash(rt_str key);
void *rt_map_find_hashed(rt_map m, rt_str key, uint64_t hash);
rt_map rt_map_put_hashed(rt_map m, rt_str key, uint64_t hash, const void *val, int64_t vsize);
void rt_map_seal(rt_map m);              /* other maps may see these entries from now on */
bool rt_map_touch(rt_map m, void *val);  /* may the owner of `m` overwrite `val`? If so, its key is now set last */
rt_map rt_map_ordered(rt_map m);         /* the same map, ready for rt_map_next to go through in order */
int64_t rt_map_next(rt_map m, int64_t i); /* first entry at or after i, or -1 */
rt_str rt_map_key(rt_map m, int64_t i);
void *rt_map_val(rt_map m, int64_t i);

#endif
