#include "rt.h"

#include <inttypes.h>
#include <pthread.h>
#include <setjmp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

/* ---------------------------------------------------------------------------
 * Crashes
 *
 * Inside a subroutine, a crash jumps back to the task runner, which records it;
 * the parent then sees it at the end of its `spawn` block. At the top level a
 * crash prints `crash: <kind> (line N)` and exits with code 101.
 * ------------------------------------------------------------------------- */

static _Thread_local jmp_buf *cur_jmp;
static _Thread_local const char *crash_kind;
static _Thread_local int crash_line;

_Noreturn void rt_crash(const char *kind, int line) {
    if (cur_jmp) {
        crash_kind = kind;
        crash_line = line;
        longjmp(*cur_jmp, 1);
    }
    fflush(stdout);
    fprintf(stderr, "crash: %s (line %d)\n", kind, line);
    exit(101);
}

rt_error rt_crash_error(const char *kind, int line) {
    char buf[160];
    int n = snprintf(buf, sizeof buf, "crash: %s (line %d)", kind, line);
    if (n >= (int)sizeof buf) n = (int)sizeof buf - 1;
    char *p = rt_alloc(n);
    memcpy(p, buf, (size_t)n);
    return (rt_error){(rt_str){p, n}};
}

/* ---------------------------------------------------------------------------
 * Memory: one arena per routine (decision 5)
 * ------------------------------------------------------------------------- */

struct rt_chunk {
    rt_chunk *next;
    int64_t size;
};

static rt_arena root_arena;
static _Thread_local rt_arena *cur_arena;

void *rt_alloc(int64_t size) {
    rt_arena *a = cur_arena;
    if (!a) rt_crash("allocation outside a routine (runtime bug)", 0);
    size = (size + 15) & ~(int64_t)15;
    if (size == 0) size = 16;
    if (size > a->left) {
        int64_t want = a->next_size ? a->next_size : 4096;
        if (a->next_size < (1 << 20)) a->next_size = want * 2;
        if (want < size) want = size;
        int64_t total = want + (int64_t)sizeof(rt_chunk) + 16;
        rt_chunk *c = malloc((size_t)total);
        if (!c) rt_crash("out of memory", 0);
        c->size = total;
        c->next = a->chunks;
        a->chunks = c;
        char *start = (char *)(c + 1);
        start += (16 - ((uintptr_t)start & 15)) & 15;
        a->ptr = start;
        a->left = ((char *)c + total) - start;
    }
    void *p = a->ptr;
    a->ptr += size;
    a->left -= size;
    return p;
}

rt_arena *rt_arena_swap(rt_arena *a) {
    rt_arena *prev = cur_arena;
    cur_arena = a;
    return prev;
}

void rt_arena_free(rt_arena *a) {
    rt_chunk *c = a->chunks;
    while (c) {
        rt_chunk *next = c->next;
        /* Poison freed memory so a missed copy shows up as garbage, not as luck. */
        memset(c, 0xAB, (size_t)c->size);
        free(c);
        c = next;
    }
    memset(a, 0, sizeof *a);
}

/* ---------------------------------------------------------------------------
 * Scheduler
 *
 * Worker threads take pending tasks from a shared LIFO list. A routine
 * waiting at the end of a `spawn` block first runs its own pending
 * subroutines itself, then sleeps until they finish.
 *
 * Routines may block for a long time (inboxes, timers, waiting on children).
 * Whenever a thread blocks while work is pending and fewer than one thread
 * per core is running, the scheduler starts another worker, so blocked
 * routines never starve runnable ones.
 *
 * Backpressure: when too many tasks are pending, `spawn` runs the new
 * subroutine itself (still isolated, with its own memory) instead of queueing.
 * ------------------------------------------------------------------------- */

enum { PENDING = 0, RUNNING = 1, DONE = 2 };
enum { MAX_PENDING = 4096, MAX_THREADS = 4096 };

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t changed = PTHREAD_COND_INITIALIZER;
static rt_task *head;
static int pending;
static int cores = 1;
static int threads; /* worker threads started */
static int idle;    /* workers waiting for work */
static int blocked; /* threads blocked in a wait */
static long dequeued; /* tasks taken off the pending list, ever */
static pthread_once_t workers_once = PTHREAD_ONCE_INIT;

static _Thread_local rt_task *cur_task;
static int debug_tasks; /* ROUTINE_DEBUG: report every subroutine ending */
_Thread_local atomic_int *rt_cancel_flag;

static pthread_mutex_t ilock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t ichanged = PTHREAD_COND_INITIALIZER;

static void *worker(void *unused);

static void start_worker(void) {
    pthread_t th;
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setstacksize(&attr, 8u << 20);
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    if (pthread_create(&th, &attr, worker, NULL) == 0) threads++;
    pthread_attr_destroy(&attr);
}

/* Call with `lock` held. */
static void maybe_add_worker(void) {
    int active = threads + 1 - blocked - idle;
    if (head && idle == 0 && active < cores && threads < MAX_THREADS) start_worker();
}

static void block_begin(void) {
    pthread_mutex_lock(&lock);
    blocked++;
    maybe_add_worker();
    pthread_mutex_unlock(&lock);
}

static void block_end(void) {
    pthread_mutex_lock(&lock);
    blocked--;
    pthread_mutex_unlock(&lock);
}

static void wake_inbox_waiters(void) {
    pthread_mutex_lock(&ilock);
    pthread_cond_broadcast(&ichanged);
    pthread_mutex_unlock(&ilock);
}

/* Call with `lock` held. Stops a task and, at once, its whole subtree.
 * Inbox waiters are woken separately (lock order). */
static void cancel_task(rt_task *t) {
    atomic_store_explicit(&t->cancel, 1, memory_order_relaxed);
    for (rt_group *g = t->groups; g; g = g->next_group) {
        for (int i = 0; i < g->n; i++) {
            if (!atomic_load_explicit(&g->tasks[i].cancel, memory_order_relaxed) && g->tasks[i].state != DONE) cancel_task(&g->tasks[i]);
        }
    }
}

/* Call with `lock` held. */
static void unregister_group(rt_group *g) {
    if (!g->owner) return;
    rt_group **p = &g->owner->groups;
    while (*p && *p != g) p = &(*p)->next_group;
    if (*p) *p = g->next_group;
    g->next_group = NULL;
}

static void unlink_task(rt_task *t) {
    if (t->prev) t->prev->next = t->next;
    else head = t->next;
    if (t->next) t->next->prev = t->prev;
    t->prev = t->next = NULL;
    pending--;
    dequeued++;
}

_Noreturn void rt_cancelled(void) {
    rt_crash("cancelled", 0);
}

static int64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static struct timespec abs_time(int64_t ns) {
    struct timespec ts = {(time_t)(ns / 1000000000), (long)(ns % 1000000000)};
    return ts;
}

/* Sleep up to `ns`; returns 1 early if the current task is cancelled. */
static int sleep_or_cancel(int64_t ns) {
    int64_t deadline = now_ns() + ns;
    int cancelled = 0;
    block_begin();
    pthread_mutex_lock(&ilock);
    for (;;) {
        if (rt_is_cancelled()) {
            cancelled = 1;
            break;
        }
        if (now_ns() >= deadline) break;
        struct timespec ts = abs_time(deadline);
        pthread_cond_timedwait(&ichanged, &ilock, &ts);
    }
    pthread_mutex_unlock(&ilock);
    block_end();
    return cancelled;
}

void rt_sleep(int64_t ns) {
    if (ns <= 0) return;
    if (sleep_or_cancel(ns)) rt_cancelled();
}

static int run_once(rt_task *t) {
    jmp_buf jb;
    jmp_buf *saved_jmp = cur_jmp;
    cur_jmp = &jb;
    t->crashed = 0;
    t->errored = 0;
    if (setjmp(jb) == 0) {
        t->errored = t->run(t->args);
    } else {
        t->crashed = 1;
        t->crash_kind = crash_kind;
        t->crash_line = crash_line;
        /* The crash skipped the frames that owned this task's groups. */
        pthread_mutex_lock(&lock);
        t->groups = NULL;
        pthread_mutex_unlock(&lock);
    }
    cur_jmp = saved_jmp;
    return t->crashed || t->errored;
}

static int is_cancel(rt_task *t) {
    return t->crashed && strcmp(t->crash_kind, "cancelled") == 0;
}

static void run_task(rt_task *t) {
    rt_arena *saved_arena = cur_arena;
    rt_task *saved_task = cur_task;
    atomic_int *saved_flag = rt_cancel_flag;
    cur_arena = &t->arena;
    cur_task = t;
    rt_cancel_flag = &t->cancel;

    int failures = 0;
    for (;;) {
        if (atomic_load_explicit(&t->cancel, memory_order_relaxed)) {
            t->crashed = 1;
            t->crash_kind = "cancelled";
            t->crash_line = 0;
            break;
        }
        int failed = run_once(t);
        if (is_cancel(t)) break;
        int again = t->policy == RT_ALWAYS || (t->policy == RT_ON_ERROR && failed);
        if (!again) break;
        if (failed) {
            failures++;
            if (failures > t->max_restarts) break;
            fflush(stdout);
            if (t->crashed)
                fprintf(stderr, "restart: crash: %s (line %d), restart %d of %lld\n", t->crash_kind,
                        t->crash_line, failures, (long long)t->max_restarts);
            else
                fprintf(stderr, "restart: returned an error, restart %d of %lld\n", failures,
                        (long long)t->max_restarts);
        }
        t->restarts++;
        rt_arena_free(&t->arena);
        cur_arena = &t->arena;
        if (failed && t->backoff_min > 0) {
            int64_t wait = t->backoff_min;
            for (int i = 1; i < failures && wait < t->backoff_max; i++) wait *= 2;
            if (wait > t->backoff_max) wait = t->backoff_max;
            if (sleep_or_cancel(wait)) {
                t->crashed = 1;
                t->crash_kind = "cancelled";
                break;
            }
        }
    }

    cur_arena = saved_arena;
    cur_task = saved_task;
    rt_cancel_flag = saved_flag;

    if (debug_tasks) {
        fprintf(stderr, "[routine] task %p ended: %s%s (line %d), restarts %d\n", (void *)t,
                t->crashed ? "crash: " : (t->errored ? "error" : "ok"), t->crashed ? t->crash_kind : "",
                t->crash_line, t->restarts);
    }

    int cancelled_siblings = 0;
    pthread_mutex_lock(&lock);
    t->state = DONE;
    rt_group *g = t->group;
    g->remaining--;
    if (g->first_mode && g->winner < 0 && !t->crashed && !t->errored) {
        g->winner = (int)(t - g->tasks);
        for (int i = 0; i < g->n; i++) {
            if (&g->tasks[i] != t && g->tasks[i].state != DONE) cancel_task(&g->tasks[i]);
        }
        cancelled_siblings = 1;
    }
    pthread_cond_broadcast(&changed);
    pthread_mutex_unlock(&lock);
    if (cancelled_siblings) wake_inbox_waiters();
}

static void *worker(void *unused) {
    (void)unused;
    pthread_mutex_lock(&lock);
    for (;;) {
        while (!head) {
            idle++;
            pthread_cond_wait(&changed, &lock);
            idle--;
        }
        rt_task *t = head;
        unlink_task(t);
        t->state = RUNNING;
        pthread_mutex_unlock(&lock);
        run_task(t);
        pthread_mutex_lock(&lock);
    }
    return NULL;
}

/* Busy routines never block, so they could hold every thread while other
 * work waits. Every 10ms, if work is pending and nothing was picked up since
 * the last check, add a worker. This guarantees progress (at the cost of
 * briefly using more threads than cores). */
static void *monitor(void *unused) {
    (void)unused;
    long seen = -1;
    for (;;) {
        struct timespec ts = {0, 10 * 1000 * 1000};
        nanosleep(&ts, NULL);
        pthread_mutex_lock(&lock);
        if (head && idle == 0 && dequeued == seen && threads < MAX_THREADS) start_worker();
        seen = dequeued;
        pthread_mutex_unlock(&lock);
    }
    return NULL;
}

static void start_workers(void) {
    long n = sysconf(_SC_NPROCESSORS_ONLN);
    const char *env = getenv("ROUTINE_THREADS");
    if (env && atoi(env) > 0) n = atoi(env);
    if (n < 1) n = 1;
    pthread_mutex_lock(&lock);
    cores = (int)n;
    for (long i = 1; i < n; i++) start_worker();
    pthread_mutex_unlock(&lock);
    pthread_t th;
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    pthread_create(&th, &attr, monitor, NULL);
    pthread_attr_destroy(&attr);
}

void rt_group_init(rt_group *g, rt_task *tasks, int n) {
    memset(tasks, 0, sizeof(rt_task) * (size_t)n);
    g->tasks = tasks;
    g->n = n;
    g->remaining = n;
    g->first_mode = 0;
    g->winner = -1;
    g->owner = cur_task;
    g->next_group = NULL;
    if (g->owner) {
        pthread_mutex_lock(&lock);
        g->next_group = g->owner->groups;
        g->owner->groups = g;
        if (atomic_load_explicit(&g->owner->cancel, memory_order_relaxed)) {
            for (int i = 0; i < n; i++) atomic_store_explicit(&tasks[i].cancel, 1, memory_order_relaxed);
        }
        pthread_mutex_unlock(&lock);
    }
}

void rt_set_restart(rt_group *g, int i, int policy, int64_t max, int64_t backoff_min, int64_t backoff_max) {
    rt_task *t = &g->tasks[i];
    t->policy = policy;
    t->max_restarts = max;
    t->backoff_min = backoff_min;
    t->backoff_max = backoff_max < backoff_min ? backoff_min : backoff_max;
}

void rt_spawn(rt_group *g, int i, int (*run)(void *), void *args) {
    pthread_once(&workers_once, start_workers);
    rt_task *t = &g->tasks[i];
    t->run = run;
    t->args = args;
    t->group = g;
    pthread_mutex_lock(&lock);
    if (pending >= MAX_PENDING) {
        t->state = RUNNING;
        pthread_mutex_unlock(&lock);
        run_task(t);
        return;
    }
    t->state = PENDING;
    t->prev = NULL;
    t->next = head;
    if (head) head->prev = t;
    head = t;
    pending++;
    maybe_add_worker();
    pthread_cond_broadcast(&changed);
    pthread_mutex_unlock(&lock);
}

static void wait_group(rt_group *g) {
    int propagated = 0;
    pthread_mutex_lock(&lock);
    for (;;) {
        if (!propagated && cur_task && atomic_load_explicit(&cur_task->cancel, memory_order_relaxed)) {
            /* We were stopped: make sure our children are too, then unwind. */
            for (int i = 0; i < g->n; i++) {
                if (g->tasks[i].state != DONE) cancel_task(&g->tasks[i]);
            }
            propagated = 1;
            pthread_mutex_unlock(&lock);
            wake_inbox_waiters();
            pthread_mutex_lock(&lock);
        }
        if (g->remaining == 0) break;
        rt_task *t = NULL;
        for (int i = 0; i < g->n; i++) {
            if (g->tasks[i].state == PENDING) {
                t = &g->tasks[i];
                break;
            }
        }
        if (t) {
            unlink_task(t);
            t->state = RUNNING;
            pthread_mutex_unlock(&lock);
            run_task(t);
            pthread_mutex_lock(&lock);
            continue;
        }
        blocked++;
        maybe_add_worker();
        pthread_cond_wait(&changed, &lock);
        blocked--;
    }
    unregister_group(g);
    if (!propagated && cur_task && atomic_load_explicit(&cur_task->cancel, memory_order_relaxed)) propagated = 1;
    pthread_mutex_unlock(&lock);
    if (propagated) {
        rt_group_free(g);
        rt_cancelled();
    }
}

void rt_wait(rt_group *g) {
    wait_group(g);
}

int rt_wait_first(rt_group *g) {
    /* g->first_mode was set before the tasks started. */
    wait_group(g);
    return g->winner;
}

void rt_group_free(rt_group *g) {
    for (int i = 0; i < g->n; i++) rt_arena_free(&g->tasks[i].arena);
}

/* ---------------------------------------------------------------------------
 * Inboxes
 * ------------------------------------------------------------------------- */

rt_inbox *rt_inbox_new(int64_t cap, int line) {
    if (cap < 1) rt_crash("inbox size must be at least 1", line);
    rt_inbox *ib = calloc(1, sizeof *ib);
    if (!ib) rt_crash("out of memory", line);
    ib->cap = cap;
    return ib;
}

rt_msg *rt_msg_new(void) {
    rt_msg *m = calloc(1, sizeof *m);
    if (!m) rt_crash("out of memory", 0);
    return m;
}

void rt_msg_free(rt_msg *m) {
    rt_arena_free(&m->arena);
    free(m);
}

void rt_inbox_send(rt_inbox *ib, rt_msg *m, int line) {
    int is_blocked = 0;
    pthread_mutex_lock(&ilock);
    for (;;) {
        if (ib->closed) {
            pthread_mutex_unlock(&ilock);
            if (is_blocked) block_end();
            rt_msg_free(m);
            rt_crash("send on closed inbox", line);
        }
        if (ib->count < ib->cap) break;
        if (rt_is_cancelled()) {
            pthread_mutex_unlock(&ilock);
            if (is_blocked) block_end();
            rt_msg_free(m);
            rt_cancelled();
        }
        if (!is_blocked) {
            pthread_mutex_unlock(&ilock);
            block_begin();
            is_blocked = 1;
            pthread_mutex_lock(&ilock);
            continue;
        }
        pthread_cond_wait(&ichanged, &ilock);
    }
    m->next = NULL;
    if (ib->tail) ib->tail->next = m;
    else ib->head = m;
    ib->tail = m;
    ib->count++;
    pthread_cond_broadcast(&ichanged);
    pthread_mutex_unlock(&ilock);
    if (is_blocked) block_end();
}

/* Call with `ilock` held and a message present. */
static rt_msg *pop(rt_inbox *ib) {
    rt_msg *m = ib->head;
    ib->head = m->next;
    if (!ib->head) ib->tail = NULL;
    ib->count--;
    m->next = NULL;
    pthread_cond_broadcast(&ichanged);
    return m;
}

int rt_first(rt_inbox **ibs, int n, int64_t timeout_ns, rt_msg **out) {
    int64_t deadline = timeout_ns >= 0 ? now_ns() + timeout_ns : -1;
    int is_blocked = 0;
    int result = -1;
    *out = NULL;
    pthread_mutex_lock(&ilock);
    for (;;) {
        int ready = -1;
        for (int i = 0; i < n; i++) {
            if (ibs[i]->count > 0 || ibs[i]->closed) {
                ready = i;
                break;
            }
        }
        if (ready >= 0) {
            if (ibs[ready]->count > 0) *out = pop(ibs[ready]);
            result = ready;
            break;
        }
        if (deadline >= 0 && now_ns() >= deadline) break;
        if (rt_is_cancelled()) {
            pthread_mutex_unlock(&ilock);
            if (is_blocked) block_end();
            rt_cancelled();
        }
        if (!is_blocked) {
            pthread_mutex_unlock(&ilock);
            block_begin();
            is_blocked = 1;
            pthread_mutex_lock(&ilock);
            continue;
        }
        if (deadline >= 0) {
            struct timespec ts = abs_time(deadline);
            pthread_cond_timedwait(&ichanged, &ilock, &ts);
        } else {
            pthread_cond_wait(&ichanged, &ilock);
        }
    }
    pthread_mutex_unlock(&ilock);
    if (is_blocked) block_end();
    return result;
}

rt_msg *rt_inbox_recv(rt_inbox *ib) {
    rt_msg *m;
    rt_first(&ib, 1, -1, &m);
    return m;
}

void rt_inbox_close(rt_inbox *ib) {
    pthread_mutex_lock(&ilock);
    ib->closed = 1;
    pthread_cond_broadcast(&ichanged);
    pthread_mutex_unlock(&ilock);
}

/* ---------------------------------------------------------------------------
 * Start-up, I/O, strings, errors
 * ------------------------------------------------------------------------- */

void rt_init(int argc, char **argv) {
    (void)argc;
    (void)argv;
    cur_arena = &root_arena;
    debug_tasks = getenv("ROUTINE_DEBUG") != NULL;
}

void rt_io_out(rt_str s) {
    flockfile(stdout);
    fwrite(s.ptr, 1, (size_t)s.len, stdout);
    fputc('\n', stdout);
    funlockfile(stdout);
}

void rt_io_err(rt_str s) {
    fflush(stdout);
    flockfile(stderr);
    fwrite(s.ptr, 1, (size_t)s.len, stderr);
    fputc('\n', stderr);
    funlockfile(stderr);
}

static rt_str copy_out(const char *buf, int64_t n) {
    char *p = rt_alloc(n);
    memcpy(p, buf, (size_t)n);
    return (rt_str){p, n};
}

rt_str rt_str_copy(rt_str s) {
    return copy_out(s.ptr, s.len);
}

rt_str rt_str_from_i64(int64_t v) {
    char buf[24];
    int n = snprintf(buf, sizeof buf, "%" PRId64, v);
    return copy_out(buf, n);
}

rt_str rt_str_from_u64(uint64_t v) {
    char buf[24];
    int n = snprintf(buf, sizeof buf, "%" PRIu64, v);
    return copy_out(buf, n);
}

rt_str rt_str_from_duration(int64_t ns) {
    static const struct {
        int64_t size;
        const char *unit;
    } units[] = {{3600000000000LL, "h"}, {60000000000LL, "m"}, {1000000000LL, "s"}, {1000000LL, "ms"}};
    char buf[40];
    int n = 0;
    for (int i = 0; i < 4; i++) {
        if (ns != 0 && ns % units[i].size == 0) {
            n = snprintf(buf, sizeof buf, "%lld%s", (long long)(ns / units[i].size), units[i].unit);
            break;
        }
    }
    if (n == 0) n = snprintf(buf, sizeof buf, "%lldns", (long long)ns);
    return copy_out(buf, n);
}

rt_str rt_str_from_bool(bool v) {
    return v ? RT_STR("true", 4) : RT_STR("false", 5);
}

rt_str rt_str_concat(int64_t n, const rt_str *parts) {
    int64_t len = 0;
    for (int64_t i = 0; i < n; i++) len += parts[i].len;
    char *p = rt_alloc(len);
    int64_t at = 0;
    for (int64_t i = 0; i < n; i++) {
        memcpy(p + at, parts[i].ptr, (size_t)parts[i].len);
        at += parts[i].len;
    }
    return (rt_str){p, len};
}

rt_error rt_arith_error(int code) {
    switch (code) {
    case 1: return (rt_error){RT_STR("overflow", 8)};
    case 2: return (rt_error){RT_STR("division by zero", 16)};
    case 3: return (rt_error){RT_STR("negative exponent", 17)};
    default: return (rt_error){RT_STR("", 0)};
    }
}

void rt_report_error(rt_error e) {
    fflush(stdout);
    fputs("error: ", stderr);
    fwrite(e.msg.ptr, 1, (size_t)e.msg.len, stderr);
    fputc('\n', stderr);
}

bool rt_str_eq(rt_str a, rt_str b) {
    return a.len == b.len && memcmp(a.ptr, b.ptr, (size_t)a.len) == 0;
}
