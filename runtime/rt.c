/* POSIX + BSD APIs (Linux needs this with -std=c11; macOS ignores it). */
#define _GNU_SOURCE
#include "rt.h"

#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <inttypes.h>
#include <netdb.h>
#include <spawn.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <sys/resource.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

/* ---------------------------------------------------------------------------
 * Crashes
 *
 * Inside a subroutine, a crash jumps back to the task runner, which records it;
 * the parent then sees it at the end of its `spawn` block. At the top level a
 * crash prints `crash: <kind> (line N)` and exits with code 101.
 * ------------------------------------------------------------------------- */

static _Thread_local sigjmp_buf *cur_jmp;
static _Thread_local const char *crash_kind;
static _Thread_local int crash_line;

_Noreturn void rt_crash(const char *kind, int line) {
    if (cur_jmp) {
        crash_kind = kind;
        crash_line = line;
        siglongjmp(*cur_jmp, 1);
    }
    fflush(stdout);
    if (line > 0) fprintf(stderr, "crash: %s (line %d)\n", kind, line);
    else fprintf(stderr, "crash: %s\n", kind);
    exit(101);
}

rt_error rt_crash_error(const char *kind, int line) {
    char buf[160];
    int n = line > 0 ? snprintf(buf, sizeof buf, "crash: %s (line %d)", kind, line)
                     : snprintf(buf, sizeof buf, "crash: %s", kind);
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

static _Thread_local struct rt_task *cur_task_for_mem;
static int64_t main_live, main_peak; /* memory of main (outside any subroutine) */
static pthread_mutex_t mem_lock = PTHREAD_MUTEX_INITIALIZER;

static void account(rt_arena *a, int64_t delta) {
    if (a->owner == RT_NO_OWNER) return;
    if (!a->owner) a->owner = cur_task_for_mem ? (void *)cur_task_for_mem : (void *)&main_live;
    if (a->owner == (void *)&main_live) {
        pthread_mutex_lock(&mem_lock);
        main_live += delta;
        if (main_live > main_peak) main_peak = main_live;
        pthread_mutex_unlock(&mem_lock);
        return;
    }
    rt_task *t = a->owner;
    pthread_mutex_lock(&mem_lock);
    t->live_bytes += delta;
    if (t->live_bytes > t->peak_bytes) t->peak_bytes = t->live_bytes;
    pthread_mutex_unlock(&mem_lock);
}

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
        account(a, total);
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
    int64_t freed = 0;
    for (rt_chunk *x = a->chunks; x; x = x->next) freed += x->size;
    /* A task's own arena is freed by its parent after the task has ended;
     * accounting for it no longer matters then. */
    if (freed && a->owner && a->owner != RT_NO_OWNER) account(a, -freed);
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
static rt_task *registry; /* every task not yet finished; guarded by `lock` */
static atomic_int tree_requested;
static int64_t program_started;
static void print_tree(void);

static void reg_add(rt_task *t) {
    t->reg_prev = NULL;
    t->reg_next = registry;
    if (registry) registry->reg_prev = t;
    registry = t;
}

static void reg_remove(rt_task *t) {
    if (t->reg_prev) t->reg_prev->reg_next = t->reg_next;
    else if (registry == t) registry = t->reg_next;
    if (t->reg_next) t->reg_next->reg_prev = t->reg_prev;
    t->reg_prev = t->reg_next = NULL;
}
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
    sigjmp_buf jb;
    sigjmp_buf *saved_jmp = cur_jmp;
    cur_jmp = &jb;
    t->crashed = 0;
    t->errored = 0;
    /* Save the signal mask: a stack-overflow crash jumps here from a signal handler. */
    if (sigsetjmp(jb, 1) == 0) {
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

static int64_t now_ns(void);
static void profile_record(rt_task *t, int64_t ns);

static void run_task(rt_task *t) {
    int64_t started = now_ns();
    pthread_mutex_lock(&lock);
    t->started_ns = started;
    pthread_mutex_unlock(&lock);
    rt_arena *saved_arena = cur_arena;
    rt_task *saved_task = cur_task;
    atomic_int *saved_flag = rt_cancel_flag;
    cur_arena = &t->arena;
    cur_task = t;
    struct rt_task *saved_mem_task = cur_task_for_mem;
    cur_task_for_mem = t;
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
    cur_task_for_mem = saved_mem_task;
    rt_cancel_flag = saved_flag;

    profile_record(t, now_ns() - started);
    if (debug_tasks) {
        fprintf(stderr, "[routine] task %p ended: %s%s (line %d), restarts %d\n", (void *)t,
                t->crashed ? "crash: " : (t->errored ? "error" : "ok"), t->crashed ? t->crash_kind : "",
                t->crash_line, t->restarts);
    }

    int cancelled_siblings = 0;
    pthread_mutex_lock(&lock);
    t->state = DONE;
    reg_remove(t);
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

static void stack_guard_thread(size_t size);

static void *worker(void *unused) {
    (void)unused;
    stack_guard_thread(8u << 20);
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
        if (atomic_exchange(&tree_requested, 0)) print_tree();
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

void rt_set_name(rt_group *g, int i, const char *name) {
    g->tasks[i].name = name;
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
    reg_add(t);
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
    m->arena.owner = RT_NO_OWNER;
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

static void *monitor(void *unused);
static void on_tree_signal(int sig) {
    (void)sig;
    atomic_store(&tree_requested, 1);
}

static int prog_argc;
static char **prog_argv;
static void profile_start(void);

void rt_init(int argc, char **argv) {
    prog_argc = argc;
    prog_argv = argv;
    cur_arena = &root_arena;
    program_started = now_ns();
    {
        /* SIGUSR1 prints the live supervision tree (see print_tree). */
        struct sigaction sa;
        memset(&sa, 0, sizeof sa);
        sa.sa_handler = on_tree_signal;
        sa.sa_flags = SA_RESTART;
        sigemptyset(&sa.sa_mask);
        sigaction(SIGUSR1, &sa, NULL);
        pthread_t th;
        pthread_attr_t attr;
        pthread_attr_init(&attr);
        pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
        pthread_create(&th, &attr, monitor, NULL);
        pthread_attr_destroy(&attr);
    }
    struct rlimit rl;
    size_t main_stack = 8u << 20;
    if (getrlimit(RLIMIT_STACK, &rl) == 0 && rl.rlim_cur != RLIM_INFINITY) main_stack = (size_t)rl.rlim_cur;
    stack_guard_thread(main_stack);
    profile_start();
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

/* ---------------------------------------------------------------------------
 * Profiling (ROUTINE_PROFILE=<file>): per routine name, how often it ran,
 * how long, its peak memory, and how often it was restarted. Written at exit;
 * `routine doc --run` reads it.
 * ------------------------------------------------------------------------- */

typedef struct {
    const char *name;
    int64_t count, total_ns, max_ns, max_bytes, restarts, failures;
} prof_entry;

enum { MAX_PROF = 512 };
static prof_entry prof[MAX_PROF];
static int nprof;
static const char *prof_path;
static int64_t prof_started;
static pthread_mutex_t prof_lock = PTHREAD_MUTEX_INITIALIZER;

static void prof_add(const char *name, int64_t ns, int64_t bytes, int restarts, int failed) {
    pthread_mutex_lock(&prof_lock);
    prof_entry *e = NULL;
    for (int i = 0; i < nprof; i++) {
        if (strcmp(prof[i].name, name) == 0) {
            e = &prof[i];
            break;
        }
    }
    if (!e && nprof < MAX_PROF) {
        e = &prof[nprof++];
        e->name = name;
    }
    if (e) {
        e->count++;
        e->total_ns += ns;
        if (ns > e->max_ns) e->max_ns = ns;
        if (bytes > e->max_bytes) e->max_bytes = bytes;
        e->restarts += restarts;
        e->failures += failed;
    }
    pthread_mutex_unlock(&prof_lock);
}

static void profile_record(rt_task *t, int64_t ns) {
    if (!prof_path) return;
    pthread_mutex_lock(&mem_lock);
    int64_t peak = t->peak_bytes;
    pthread_mutex_unlock(&mem_lock);
    prof_add(t->name ? t->name : "<unnamed>", ns, peak, t->restarts, t->crashed || t->errored);
}

static void profile_write(void) {
    pthread_mutex_lock(&mem_lock);
    int64_t peak = main_peak;
    pthread_mutex_unlock(&mem_lock);
    prof_add("main", now_ns() - prof_started, peak, 0, 0);
    FILE *f = fopen(prof_path, "w");
    if (!f) return;
    pthread_mutex_lock(&prof_lock);
    for (int i = 0; i < nprof; i++) {
        fprintf(f, "%s\t%lld\t%lld\t%lld\t%lld\t%lld\t%lld\n", prof[i].name, (long long)prof[i].count,
                (long long)prof[i].total_ns, (long long)prof[i].max_ns, (long long)prof[i].max_bytes,
                (long long)prof[i].restarts, (long long)prof[i].failures);
    }
    pthread_mutex_unlock(&prof_lock);
    fclose(f);
}

static void profile_start(void) {
    prof_path = getenv("ROUTINE_PROFILE");
    if (!prof_path || !*prof_path) {
        prof_path = NULL;
        return;
    }
    prof_started = now_ns();
    atexit(profile_write);
}

/* ---------------------------------------------------------------------------
 * Capabilities (decision 11)
 * ------------------------------------------------------------------------- */

static char *cstr(rt_str s) {
    char *p = malloc((size_t)s.len + 1);
    if (!p) rt_crash("out of memory", 0);
    memcpy(p, s.ptr, (size_t)s.len);
    p[s.len] = 0;
    return p;
}

static int has_nul(rt_str s) {
    return memchr(s.ptr, 0, (size_t)s.len) != NULL;
}

/* Absolute, lexically normalized path (no `.`/`..`; symlinks not resolved). */
static char *norm_path(const char *in) {
    char cwd[4096] = "";
    if (in[0] != '/' && !getcwd(cwd, sizeof cwd)) cwd[0] = 0;
    size_t n = strlen(cwd) + strlen(in) + 3;
    char *full = malloc(n), *out = malloc(n);
    if (!full || !out) rt_crash("out of memory", 0);
    snprintf(full, n, "%s/%s", in[0] == '/' ? "" : cwd, in);
    size_t len = 0;
    char *save = NULL;
    for (char *seg = strtok_r(full, "/", &save); seg; seg = strtok_r(NULL, "/", &save)) {
        if (strcmp(seg, ".") == 0) continue;
        if (strcmp(seg, "..") == 0) {
            while (len > 0 && out[len - 1] != '/') len--;
            if (len > 0) len--;
            continue;
        }
        out[len++] = '/';
        size_t sl = strlen(seg);
        memcpy(out + len, seg, sl);
        len += sl;
    }
    if (len == 0) out[len++] = '/';
    out[len] = 0;
    free(full);
    return out;
}

/* Resolve symlinks in the longest existing prefix of a path, then append the
 * rest. Paths that don't exist yet (a file about to be written) still get
 * their existing parent folders resolved. */
static char *resolve_path(const char *in) {
    char *p = norm_path(in);
    size_t len = strlen(p);
    for (size_t cut = len; cut > 0; cut--) {
        if (cut != len && p[cut] != '/') continue;
        char saved = p[cut];
        p[cut] = 0;
        char real[4096];
        int ok = realpath(cut ? p : "/", real) != NULL;
        p[cut] = saved;
        if (ok) {
            size_t n = strlen(real) + strlen(p + cut) + 2;
            char *out = malloc(n);
            if (!out) rt_crash("out of memory", 0);
            snprintf(out, n, "%s%s", strcmp(real, "/") == 0 && p[cut] == '/' ? "" : real, p + cut);
            free(p);
            return out;
        }
    }
    return p;
}

static int path_allowed(const char *pattern, const char *path) {
    char *a = resolve_path(pattern), *b = resolve_path(path);
    size_t al = strlen(a);
    int ok = strcmp(a, b) == 0 || strcmp(a, "/") == 0 || (strncmp(a, b, al) == 0 && b[al] == '/');
    free(a);
    free(b);
    return ok;
}

static int host_allowed(const char *pattern, const char *host, int64_t port) {
    char pat[512];
    snprintf(pat, sizeof pat, "%s", pattern);
    char *colon = strrchr(pat, ':');
    if (colon) {
        *colon = 0;
        const char *pp = colon + 1;
        if (strcmp(pp, "*") != 0 && strtoll(pp, NULL, 10) != port) return 0;
    }
    if (strcmp(pat, "*") == 0 || strcasecmp(pat, host) == 0) return 1;
    if (pat[0] == '*' && pat[1] == '.') {
        size_t hl = strlen(host), sl = strlen(pat + 1);
        return hl > sl && strcasecmp(host + hl - sl, pat + 1) == 0;
    }
    return 0;
}

static const char *cap_name(int kind) {
    switch (kind) {
    case RT_CAP_FS_READ: return "fs.read";
    case RT_CAP_FS_WRITE: return "fs.write";
    case RT_CAP_NET: return "net";
    case RT_CAP_PROC: return "proc";
    default: return "env";
    }
}

/* Crash unless `caps` allow `kind` on `what` (a path, `host:port`, command or name). */
static void require(const rt_caps *caps, int kind, const char *what, const char *host, int64_t port, int line) {
    if (!caps || caps->n < 0) return;
    for (int i = 0; i < caps->n; i++) {
        const rt_cap *c = &caps->caps[i];
        if (c->kind != kind) continue;
        if (!c->pattern) return;
        int ok;
        if (kind == RT_CAP_FS_READ || kind == RT_CAP_FS_WRITE) ok = path_allowed(c->pattern, what);
        else if (kind == RT_CAP_NET) ok = host_allowed(c->pattern, host, port);
        else ok = strcmp(c->pattern, what) == 0;
        if (ok) return;
    }
    size_t n = strlen(what) + 64;
    char *msg = malloc(n); /* kept: the crash text outlives this frame */
    if (!msg) rt_crash("out of memory", line);
    snprintf(msg, n, "capability denied: %s %s", cap_name(kind), what);
    rt_crash(msg, line);
}

static rt_error error_text(const char *fmt, const char *a, const char *b) {
    char buf[1024];
    int n = snprintf(buf, sizeof buf, fmt, a, b);
    if (n >= (int)sizeof buf) n = (int)sizeof buf - 1;
    return (rt_error){copy_out(buf, n)};
}

/* ---------------------------------------------------------------------------
 * std.fs
 * ------------------------------------------------------------------------- */

static char *checked_path(rt_str path, int kind, const rt_caps *caps, int line) {
    if (has_nul(path)) rt_crash("path contains a NUL byte", line);
    char *p = cstr(path);
    require(caps, kind, p, NULL, 0, line);
    return p;
}

int rt_fs_read(rt_str path, rt_str *out, rt_error *err, const rt_caps *caps, int line) {
    char *p = checked_path(path, RT_CAP_FS_READ, caps, line);
    FILE *f = fopen(p, "rb");
    if (!f) {
        *err = error_text("cannot read %s: %s", p, strerror(errno));
        free(p);
        return 1;
    }
    int64_t cap = 4096, len = 0;
    char *buf = malloc((size_t)cap);
    size_t got;
    while (buf && (got = fread(buf + len, 1, (size_t)(cap - len), f)) > 0) {
        len += (int64_t)got;
        if (len == cap) {
            cap *= 2;
            char *nb = realloc(buf, (size_t)cap);
            if (!nb) {
                free(buf);
                buf = NULL;
            }
            buf = nb;
        }
    }
    int failed = ferror(f) || !buf;
    fclose(f);
    if (failed) {
        *err = error_text("cannot read %s: %s", p, buf ? "read error" : "out of memory");
        free(buf);
        free(p);
        return 1;
    }
    *out = copy_out(buf, len);
    free(buf);
    free(p);
    return 0;
}

int rt_fs_write(rt_str path, rt_str data, rt_error *err, const rt_caps *caps, int line) {
    char *p = checked_path(path, RT_CAP_FS_WRITE, caps, line);
    FILE *f = fopen(p, "wb");
    if (!f) {
        *err = error_text("cannot write %s: %s", p, strerror(errno));
        free(p);
        return 1;
    }
    size_t put = fwrite(data.ptr, 1, (size_t)data.len, f);
    int failed = fclose(f) != 0 || put != (size_t)data.len;
    if (failed) *err = error_text("cannot write %s: %s", p, "write error");
    free(p);
    return failed;
}

int rt_fs_remove(rt_str path, rt_error *err, const rt_caps *caps, int line) {
    char *p = checked_path(path, RT_CAP_FS_WRITE, caps, line);
    int failed = remove(p) != 0;
    if (failed) *err = error_text("cannot remove %s: %s", p, strerror(errno));
    free(p);
    return failed;
}

bool rt_fs_exists(rt_str path, const rt_caps *caps, int line) {
    char *p = checked_path(path, RT_CAP_FS_READ, caps, line);
    struct stat st;
    bool ok = stat(p, &st) == 0;
    free(p);
    return ok;
}

static int cmp_str(const void *a, const void *b) {
    const rt_str *x = a, *y = b;
    int64_t n = x->len < y->len ? x->len : y->len;
    int c = memcmp(x->ptr, y->ptr, (size_t)n);
    return c ? c : (x->len > y->len) - (x->len < y->len);
}

int rt_fs_list(rt_str path, rt_strs *out, rt_error *err, const rt_caps *caps, int line) {
    char *p = checked_path(path, RT_CAP_FS_READ, caps, line);
    DIR *d = opendir(p);
    if (!d) {
        *err = error_text("cannot list %s: %s", p, strerror(errno));
        free(p);
        return 1;
    }
    int64_t cap = 16, n = 0;
    rt_str *items = malloc(sizeof(rt_str) * (size_t)cap);
    struct dirent *e;
    while (items && (e = readdir(d)) != NULL) {
        if (strcmp(e->d_name, ".") == 0 || strcmp(e->d_name, "..") == 0) continue;
        if (n == cap) {
            cap *= 2;
            rt_str *ni = realloc(items, sizeof(rt_str) * (size_t)cap);
            if (!ni) {
                free(items);
                items = NULL;
                break;
            }
            items = ni;
        }
        items[n++] = copy_out(e->d_name, (int64_t)strlen(e->d_name));
    }
    closedir(d);
    free(p);
    if (!items) rt_crash("out of memory", line);
    qsort(items, (size_t)n, sizeof(rt_str), cmp_str);
    rt_str *arr = rt_alloc(n * (int64_t)sizeof(rt_str));
    memcpy(arr, items, sizeof(rt_str) * (size_t)n);
    free(items);
    *out = (rt_strs){arr, n};
    return 0;
}

/* ---------------------------------------------------------------------------
 * std.net: plain HTTP/1.0 GET over TCP (no TLS yet)
 * ------------------------------------------------------------------------- */

int rt_net_get(rt_str host_s, int64_t port, rt_str path_s, rt_str *out, rt_error *err, const rt_caps *caps, int line) {
    if (has_nul(host_s) || has_nul(path_s)) rt_crash("host or path contains a NUL byte", line);
    char *host = cstr(host_s), *path = cstr(path_s);
    char what[600];
    snprintf(what, sizeof what, "%s:%lld", host, (long long)port);
    require(caps, RT_CAP_NET, what, host, port, line);
    if (port < 1 || port > 65535) {
        *err = error_text("bad port in %s%s", what, "");
        free(host);
        free(path);
        return 1;
    }
    char portstr[16];
    snprintf(portstr, sizeof portstr, "%lld", (long long)port);

    block_begin();
    struct addrinfo hints = {0}, *res = NULL;
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    int gai = getaddrinfo(host, portstr, &hints, &res);
    int fd = -1;
    const char *why = NULL;
    if (gai != 0) {
        why = gai_strerror(gai);
    } else {
        for (struct addrinfo *a = res; a; a = a->ai_next) {
            fd = socket(a->ai_family, a->ai_socktype, a->ai_protocol);
            if (fd < 0) continue;
            struct timeval tv = {30, 0};
            setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
            setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
            if (connect(fd, a->ai_addr, a->ai_addrlen) == 0) break;
            why = strerror(errno);
            close(fd);
            fd = -1;
        }
        freeaddrinfo(res);
    }
    if (fd < 0) {
        block_end();
        *err = error_text("cannot connect to %s: %s", what, why ? why : "no address");
        free(host);
        free(path);
        return 1;
    }
    char req[2048];
    int rn = snprintf(req, sizeof req, "GET %s HTTP/1.0\r\nHost: %s\r\nConnection: close\r\n\r\n",
                      path[0] ? path : "/", host);
    int failed = rn >= (int)sizeof req || send(fd, req, (size_t)rn, 0) != rn;
    int64_t cap = 8192, len = 0;
    char *buf = malloc((size_t)cap);
    while (!failed && buf) {
        if (len == cap) {
            cap *= 2;
            char *nb = realloc(buf, (size_t)cap);
            if (!nb) break;
            buf = nb;
        }
        ssize_t got = recv(fd, buf + len, (size_t)(cap - len), 0);
        if (got < 0) failed = 1;
        if (got <= 0) break;
        len += got;
    }
    close(fd);
    block_end();
    if (failed || !buf) {
        *err = error_text("request to %s failed: %s", what, strerror(errno));
        free(buf);
        free(host);
        free(path);
        return 1;
    }
    int status = 0;
    if (len >= 12 && memcmp(buf, "HTTP/", 5) == 0) {
        const char *sp = memchr(buf, ' ', (size_t)len);
        if (sp) status = atoi(sp + 1);
    }
    const char *body = NULL;
    for (int64_t i = 0; i + 3 < len; i++) {
        if (memcmp(buf + i, "\r\n\r\n", 4) == 0) {
            body = buf + i + 4;
            break;
        }
    }
    if (status < 200 || status >= 300 || !body) {
        char code[32];
        snprintf(code, sizeof code, "%d", status);
        *err = error_text("%s answered HTTP %s", what, code);
        free(buf);
        free(host);
        free(path);
        return 1;
    }
    *out = copy_out(body, len - (int64_t)(body - buf));
    free(buf);
    free(host);
    free(path);
    return 0;
}

/* ---------------------------------------------------------------------------
 * std.proc: run a command, capture stdout
 * ------------------------------------------------------------------------- */

int rt_proc_run(rt_str cmd_s, rt_strs args, rt_str *out, rt_error *err, const rt_caps *caps, int line) {
    if (has_nul(cmd_s)) rt_crash("command contains a NUL byte", line);
    char *cmd = cstr(cmd_s);
    require(caps, RT_CAP_PROC, cmd, NULL, 0, line);
    char **argv = calloc((size_t)args.len + 2, sizeof(char *));
    if (!argv) rt_crash("out of memory", line);
    argv[0] = cmd;
    for (int64_t i = 0; i < args.len; i++) {
        if (has_nul(args.ptr[i])) rt_crash("argument contains a NUL byte", line);
        argv[i + 1] = cstr(args.ptr[i]);
    }
    int fds[2];
    if (pipe(fds) != 0) rt_crash("cannot create a pipe", line);
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, fds[1], 1);
    posix_spawn_file_actions_addclose(&fa, fds[0]);
    posix_spawn_file_actions_addclose(&fa, fds[1]);
    fflush(stdout);
    pid_t pid;
    int rc = posix_spawnp(&pid, cmd, &fa, NULL, argv, environ);
    posix_spawn_file_actions_destroy(&fa);
    close(fds[1]);
    int result = 0;
    if (rc != 0) {
        close(fds[0]);
        *err = error_text("cannot run `%s`: %s", cmd, strerror(rc));
        result = 1;
    } else {
        block_begin();
        int64_t cap = 4096, len = 0;
        char *buf = malloc((size_t)cap);
        while (buf) {
            if (len == cap) {
                cap *= 2;
                char *nb = realloc(buf, (size_t)cap);
                if (!nb) {
                    free(buf);
                    buf = NULL;
                    break;
                }
                buf = nb;
            }
            ssize_t got = read(fds[0], buf + len, (size_t)(cap - len));
            if (got < 0 && errno == EINTR) continue;
            if (got <= 0) break;
            len += got;
        }
        close(fds[0]);
        int status = 0;
        while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {
        }
        block_end();
        if (!buf) rt_crash("out of memory", line);
        if (WIFEXITED(status) && WEXITSTATUS(status) == 0) {
            *out = copy_out(buf, len);
        } else {
            char code[32];
            if (WIFEXITED(status)) snprintf(code, sizeof code, "code %d", WEXITSTATUS(status));
            else snprintf(code, sizeof code, "signal %d", WTERMSIG(status));
            *err = error_text("`%s` exited with %s", cmd, code);
            result = 1;
        }
        free(buf);
    }
    for (int64_t i = 0; i < args.len; i++) free(argv[i + 1]);
    free(argv);
    free(cmd);
    return result;
}

/* ---------------------------------------------------------------------------
 * std.env
 * ------------------------------------------------------------------------- */

int rt_env_get(rt_str name_s, rt_str *out, const rt_caps *caps, int line) {
    if (has_nul(name_s)) rt_crash("name contains a NUL byte", line);
    char *name = cstr(name_s);
    require(caps, RT_CAP_ENV, name, NULL, 0, line);
    const char *v = getenv(name);
    free(name);
    if (!v) return 0;
    *out = copy_out(v, (int64_t)strlen(v));
    return 1;
}

rt_strs rt_env_args(void) {
    int64_t n = prog_argc > 1 ? prog_argc - 1 : 0;
    rt_str *arr = rt_alloc(n * (int64_t)sizeof(rt_str));
    for (int64_t i = 0; i < n; i++) arr[i] = copy_out(prog_argv[i + 1], (int64_t)strlen(prog_argv[i + 1]));
    return (rt_strs){arr, n};
}

/* ---------------------------------------------------------------------------
 * Strings
 * ------------------------------------------------------------------------- */

int64_t rt_str_find(rt_str s, rt_str sub) {
    if (sub.len == 0) return 0;
    for (int64_t i = 0; i + sub.len <= s.len; i++) {
        if (memcmp(s.ptr + i, sub.ptr, (size_t)sub.len) == 0) return i;
    }
    return -1;
}

bool rt_str_starts_with(rt_str s, rt_str p) {
    return p.len <= s.len && memcmp(s.ptr, p.ptr, (size_t)p.len) == 0;
}

bool rt_str_ends_with(rt_str s, rt_str p) {
    return p.len <= s.len && memcmp(s.ptr + s.len - p.len, p.ptr, (size_t)p.len) == 0;
}

static int is_space(char c) {
    return c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\v' || c == '\f';
}

rt_str rt_str_trim(rt_str s) {
    int64_t a = 0, b = s.len;
    while (a < b && is_space(s.ptr[a])) a++;
    while (b > a && is_space(s.ptr[b - 1])) b--;
    return (rt_str){s.ptr + a, b - a};
}

/* The parts point into `s` (no copying). */
rt_strs rt_str_split(rt_str s, rt_str sep, int line) {
    if (sep.len == 0) rt_crash("empty separator", line);
    int64_t n = 1;
    for (int64_t i = 0; i + sep.len <= s.len;) {
        if (memcmp(s.ptr + i, sep.ptr, (size_t)sep.len) == 0) {
            n++;
            i += sep.len;
        } else {
            i++;
        }
    }
    rt_str *parts = rt_alloc(n * (int64_t)sizeof(rt_str));
    int64_t k = 0, start = 0;
    for (int64_t i = 0; i + sep.len <= s.len;) {
        if (memcmp(s.ptr + i, sep.ptr, (size_t)sep.len) == 0) {
            parts[k++] = (rt_str){s.ptr + start, i - start};
            i += sep.len;
            start = i;
        } else {
            i++;
        }
    }
    parts[k++] = (rt_str){s.ptr + start, s.len - start};
    return (rt_strs){parts, k};
}

static rt_error quoted_error(const char *before, rt_str s, const char *after) {
    char buf[200];
    int64_t shown = s.len > 64 ? 64 : s.len;
    int n = snprintf(buf, sizeof buf, "%s\"%.*s%s\"%s", before, (int)shown, s.ptr, s.len > 64 ? "..." : "", after);
    if (n >= (int)sizeof buf) n = (int)sizeof buf - 1;
    return (rt_error){copy_out(buf, n)};
}

int rt_parse_int(rt_str s, __int128 lo, __int128 hi, const char *type, __int128 *out, rt_error *err) {
    rt_str t = rt_str_trim(s);
    int64_t i = 0;
    int neg = 0;
    if (i < t.len && (t.ptr[i] == '-' || t.ptr[i] == '+')) neg = t.ptr[i++] == '-';
    if (i >= t.len) {
        *err = quoted_error("not a number: ", s, "");
        return 1;
    }
    __int128 v = 0;
    int big = 0;
    for (; i < t.len; i++) {
        char c = t.ptr[i];
        if (c == '_') continue;
        if (c < '0' || c > '9') {
            *err = quoted_error("not a number: ", s, "");
            return 1;
        }
        if (v > ((__int128)1 << 100)) big = 1;
        else v = v * 10 + (c - '0');
    }
    if (neg) v = -v;
    if (big || v < lo || v > hi) {
        char buf[200];
        int n = snprintf(buf, sizeof buf, "%.*s does not fit in %s", (int)(t.len > 64 ? 64 : t.len), t.ptr, type);
        if (n >= (int)sizeof buf) n = (int)sizeof buf - 1;
        *err = (rt_error){copy_out(buf, n)};
        return 1;
    }
    *out = v;
    return 0;
}

/* ---------------------------------------------------------------------------
 * Stack overflow
 *
 * Every thread gets a small alternate signal stack. A SIGSEGV/SIGBUS whose
 * address lies just below the thread's stack is a stack overflow: inside a
 * subroutine it becomes an ordinary contained crash (via siglongjmp back to
 * the task runner); at the top level the program prints
 * `crash: stack overflow` and exits with code 101. Any other fault is a
 * runtime bug and is reported as such.
 * ------------------------------------------------------------------------- */

static _Thread_local char *stack_hi;  /* highest address of this thread's stack (approx.) */
static _Thread_local size_t stack_len; /* its size */

static void say(const char *msg) {
    ssize_t r = write(2, msg, strlen(msg));
    (void)r;
}

static void on_fault(int sig, siginfo_t *info, void *ctx) {
    (void)ctx;
    char *addr = info->si_addr;
    /* The guard region sits below the stack; allow some slack either side. */
    int overflow = stack_hi && addr <= stack_hi && addr + stack_len + (1u << 20) >= stack_hi;
    if (overflow && cur_jmp) {
        crash_kind = "stack overflow";
        crash_line = 0;
        siglongjmp(*cur_jmp, 1);
    }
    if (overflow) {
        say("crash: stack overflow\n");
        _exit(101);
    }
    say(sig == SIGBUS ? "crash: bus error (a bug in the Routine runtime)\n"
                      : "crash: memory fault (a bug in the Routine runtime)\n");
    _exit(101);
}

static pthread_once_t fault_once = PTHREAD_ONCE_INIT;

static void install_fault_handler(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_fault;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGSEGV, &sa, NULL);
    sigaction(SIGBUS, &sa, NULL);
}

static void stack_guard_thread(size_t size) {
    char here;
    stack_hi = &here;
    stack_len = size;
    size_t alt_size = 64 * 1024;
    void *alt = malloc(alt_size); /* lives as long as the thread */
    if (alt) {
        stack_t ss;
        memset(&ss, 0, sizeof ss);
        ss.ss_sp = alt;
        ss.ss_size = alt_size;
        sigaltstack(&ss, NULL);
    }
    pthread_once(&fault_once, install_fault_handler);
}

/* ---------------------------------------------------------------------------
 * Live supervision tree: `kill -USR1 <pid>` prints every running routine with
 * its memory, uptime and restarts to stderr. Printed by the monitor thread,
 * never from the signal handler.
 * ------------------------------------------------------------------------- */

typedef struct {
    const rt_task *self, *parent;
    const char *name;
    int64_t started, live;
    int restarts;
} tree_row;

static void fmt_size(char *buf, size_t n, int64_t b) {
    if (b >= 1048576) snprintf(buf, n, "%.1f MB", (double)b / 1048576.0);
    else if (b >= 1024) snprintf(buf, n, "%.1f KB", (double)b / 1024.0);
    else snprintf(buf, n, "%lld B", (long long)b);
}

static void print_rows(FILE *f, tree_row *rows, int n, const rt_task *parent, const char *prefix, int64_t now, int depth) {
    int count = 0;
    for (int i = 0; i < n; i++) count += rows[i].parent == parent;
    int seen = 0;
    for (int i = 0; i < n && depth < 64; i++) {
        if (rows[i].parent != parent) continue;
        int last = ++seen == count;
        char mem[32];
        fmt_size(mem, sizeof mem, rows[i].live);
        fprintf(f, "%s%s%s", prefix, last ? "└── " : "├── ", rows[i].name);
        if (rows[i].started) fprintf(f, "  mem %s  up %.2fs", mem, (double)(now - rows[i].started) / 1e9);
        else fprintf(f, "  (waiting to start)");
        if (rows[i].restarts) fprintf(f, "  restarts %d", rows[i].restarts);
        fputc('\n', f);
        char next[512];
        snprintf(next, sizeof next, "%s%s", prefix, last ? "    " : "│   ");
        print_rows(f, rows, n, rows[i].self, next, now, depth + 1);
    }
}

static void print_tree(void) {
    pthread_mutex_lock(&lock);
    int n = 0;
    for (rt_task *t = registry; t; t = t->reg_next) n++;
    tree_row *rows = calloc((size_t)n + 1, sizeof *rows);
    if (!rows) {
        pthread_mutex_unlock(&lock);
        return;
    }
    int i = 0;
    pthread_mutex_lock(&mem_lock);
    for (rt_task *t = registry; t; t = t->reg_next, i++) {
        rows[i] = (tree_row){t, t->group ? t->group->owner : NULL, t->name ? t->name : "<closure>",
                             t->started_ns, t->live_bytes, atomic_load(&t->restarts)};
    }
    int64_t main_mem = main_live;
    pthread_mutex_unlock(&mem_lock);
    pthread_mutex_unlock(&lock);
    /* A parent that already left the registry: show the child under main. */
    for (i = 0; i < n; i++) {
        int found = rows[i].parent == NULL;
        for (int j = 0; j < n && !found; j++) found = rows[j].self == rows[i].parent;
        if (!found) rows[i].parent = NULL;
    }
    int64_t now = now_ns();
    char mem[32];
    fmt_size(mem, sizeof mem, main_mem);
    flockfile(stderr);
    fprintf(stderr, "routine tree (pid %d, %d routine%s running):\n", (int)getpid(), n + 1, n ? "s" : "");
    fprintf(stderr, "main  mem %s  up %.2fs\n", mem, (double)(now - program_started) / 1e9);
    print_rows(stderr, rows, n, NULL, "", now, 0);
    funlockfile(stderr);
    free(rows);
}

/* ---------------------------------------------------------------------------
 * Lists: amortized push
 *
 * Buffers made by push carry a header with how many slots are taken. A list
 * value {ptr, len, cap} may append in place only if it ends exactly where the
 * buffer's taken slots end; the atomic claim makes sure that when two values
 * share a buffer, only one of them extends it. Other values never look past
 * their own `len`, so in-place appends are invisible to them.
 * ------------------------------------------------------------------------- */

typedef struct {
    _Atomic int64_t used;
    int64_t pad;
} list_hdr;

void *rt_list_push(void *ptr, int64_t len, int64_t cap, int64_t elem, int64_t *new_cap) {
    if (cap > len) {
        list_hdr *h = (list_hdr *)ptr - 1;
        int64_t expect = len;
        if (atomic_compare_exchange_strong(&h->used, &expect, len + 1)) {
            *new_cap = cap;
            return ptr;
        }
    }
    int64_t n = len < 4 ? 8 : len * 2;
    list_hdr *h = rt_alloc((int64_t)sizeof(list_hdr) + n * elem);
    atomic_store(&h->used, len + 1);
    void *data = h + 1;
    if (len) memcpy(data, ptr, (size_t)(len * elem));
    *new_cap = n;
    return data;
}

/* ---------------------------------------------------------------------------
 * net.fetch: http(s) through the system's libcurl, loaded on first use
 *
 * Loading at run time means no build dependency, and certificates come from
 * the system. Capabilities are checked on the URL as parsed here, and curl is
 * given a URL rebuilt from those same parts, so the two can't disagree on the
 * host. Redirects and proxies are off: both would contact an unchecked host.
 * ------------------------------------------------------------------------- */

typedef void CURL;
static struct {
    int ok;
    CURL *(*init)(void);
    int (*setopt)(CURL *, int, ...);
    int (*perform)(CURL *);
    int (*getinfo)(CURL *, int, ...);
    void (*cleanup)(CURL *);
    const char *(*strerror)(int);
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
    curl.ok = global_init && curl.init && curl.setopt && curl.perform && curl.getinfo && curl.cleanup &&
              curl.strerror && global_init(3 /* CURL_GLOBAL_ALL */) == 0;
}

typedef struct {
    char *buf;
    size_t len, cap;
} fetch_buf;

static size_t fetch_write(char *data, size_t size, size_t n, void *arg) {
    fetch_buf *b = arg;
    n *= size;
    if (b->len + n > b->cap) {
        size_t cap = (b->len + n) * 2;
        char *nb = realloc(b->buf, cap);
        if (!nb) return 0; /* curl reports a write error */
        b->buf = nb;
        b->cap = cap;
    }
    if (n) memcpy(b->buf + b->len, data, n);
    b->len += n;
    return n;
}

/* Called by curl about once a second, or more: stops when the routine is. */
static int fetch_progress(void *arg, int64_t a, int64_t b, int64_t c, int64_t d) {
    (void)arg, (void)a, (void)b, (void)c, (void)d;
    return rt_is_cancelled();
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

int rt_net_fetch(rt_str url_s, rt_str *out, rt_error *err, const rt_caps *caps, int line) {
    if (has_nul(url_s)) rt_crash("URL contains a NUL byte", line);
    char *url = cstr(url_s);
    char host[254], what[300];
    int tls;
    int64_t port;
    const char *rest = parse_url(url, &tls, host, &port);
    if (!rest) {
        *err = error_text("bad URL: %s%s", url, "");
        free(url);
        return 1;
    }
    snprintf(what, sizeof what, "%s:%lld", host, (long long)port);
    require(caps, RT_CAP_NET, what, host, port, line);
    pthread_once(&curl_once, curl_load);
    CURL *c = curl.ok ? curl.init() : NULL;
    if (!c) {
        *err = error_text("cannot fetch %s: %s", what, "libcurl is not installed on this system");
        free(url);
        return 1;
    }
    size_t n = strlen(rest) + sizeof what + 16;
    char *safe = malloc(n);
    if (!safe) rt_crash("out of memory", line);
    snprintf(safe, n, "%s://%s%s%s", tls ? "https" : "http", what, *rest == '/' ? "" : "/", rest);

    fetch_buf body = {0};
    /* Option numbers are part of libcurl's stable ABI (curl/curl.h). */
    int bad = curl.setopt(c, 10002 /* URL */, safe) | curl.setopt(c, 181 /* PROTOCOLS */, 3L /* http, https */) |
              curl.setopt(c, 52 /* FOLLOWLOCATION */, 0L) | curl.setopt(c, 10004 /* PROXY */, "") |
              curl.setopt(c, 64 /* SSL_VERIFYPEER */, 1L) | curl.setopt(c, 81 /* SSL_VERIFYHOST */, 2L) |
              curl.setopt(c, 99 /* NOSIGNAL */, 1L) | curl.setopt(c, 78 /* CONNECTTIMEOUT */, 30L) |
              curl.setopt(c, 19 /* LOW_SPEED_LIMIT */, 1L) | curl.setopt(c, 20 /* LOW_SPEED_TIME */, 30L) |
              curl.setopt(c, 10018 /* USERAGENT */, "routine") |
              curl.setopt(c, 20011 /* WRITEFUNCTION */, fetch_write) | curl.setopt(c, 10001 /* WRITEDATA */, &body) |
              curl.setopt(c, 43 /* NOPROGRESS */, 0L) | curl.setopt(c, 20219 /* XFERINFOFUNCTION */, fetch_progress);
    int rc = -1;
    if (!bad) {
        block_begin();
        rc = curl.perform(c);
        block_end();
    }
    long status = 0;
    if (rc == 0) curl.getinfo(c, 0x200002 /* RESPONSE_CODE */, &status);
    curl.cleanup(c);
    free(safe);
    free(url);
    if (rt_is_cancelled()) {
        free(body.buf);
        rt_cancelled();
    }
    int failed = 1;
    if (rc != 0) {
        *err = error_text("cannot fetch %s: %s", what, bad ? "this libcurl is too old" : curl.strerror(rc));
    } else if (status < 200 || status >= 300) {
        char code[64];
        snprintf(code, sizeof code, "%ld%s", status, status >= 300 && status < 400 ? " (redirects are not followed)" : "");
        *err = error_text("%s answered HTTP %s", what, code);
    } else {
        *out = copy_out(body.buf ? body.buf : "", (int64_t)body.len);
        failed = 0;
    }
    free(body.buf);
    return failed;
}
