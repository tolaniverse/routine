/* POSIX + BSD APIs (Linux needs this with -std=c11; macOS ignores it). */
#define _GNU_SOURCE
#define __APPLE_USE_RFC_3542 1 /* IPv6 hop limits on macOS */
#include "rt.h"

#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <inttypes.h>
#include <fcntl.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <sys/ioctl.h>
#ifdef __linux__
#include <netpacket/packet.h>
#else
#include <net/if_dl.h>
#endif
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <spawn.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/wait.h>
#ifdef __APPLE__
#include <sys/ucontext.h> /* the type only; the routines are deprecated there */
#else
#include <ucontext.h>
#endif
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

/* "line 3", or "shop/cart.rn line 3" for a file that isn't the main one. */
static const char *place(int line, char *buf, size_t n) {
    int file = line / RT_FILE_LINES, at = line % RT_FILE_LINES;
    if (line == 0) snprintf(buf, n, "unknown line");
    else if (file > 0 && file < rt_files.count) snprintf(buf, n, "%s line %d", rt_files.names[file], at);
    else snprintf(buf, n, "line %d", at);
    return buf;
}

/* ---- traces ---- */

enum { TRACE_FIRST = 20, TRACE_LAST = 8, TRACE_MAX = TRACE_FIRST + TRACE_LAST + 1 };
static _Thread_local rt_step crash_steps[TRACE_MAX];
static _Thread_local int crash_step_count;
static char *main_hi; /* above every frame of the main thread */

/* Can memory be read? Asks the system, which doesn't crash. */
static int readable(const void *p, size_t n) {
    int fd[2];
    if (pipe(fd) != 0) return 0;
    int ok = write(fd[1], p, n) == (ssize_t)n;
    close(fd[0]);
    close(fd[1]);
    return ok;
}

/* Frames of calls that the C compiler merged can be in any order. */
enum { FRAME_SLACK = 4096 };

/* Traces cross a spawn into the parent's frames. A parent may park at its `}`,
 * and then its stack is reused; so it keeps its own trace in the group first
 * (snapshot), and a child's trace uses that. Until then the parent's frames are
 * live, and snap_lock keeps it from parking while a child reads them. */
static pthread_mutex_t snap_lock = PTHREAD_MUTEX_INITIALIZER;
static _Thread_local int snap_held;

typedef struct {
    rt_step *out, last[TRACE_LAST], now;
    int n;
    int64_t more; /* steps after the first ones */
} steps;

static void step_add(steps *s, rt_step next) {
    if (s->now.line == next.line && s->now.spawned == next.spawned && next.line != 0 && s->now.times > 0) {
        s->now.times += next.times;
        return;
    }
    if (s->now.line != 0 || s->now.times != 0) {
        if (s->n < TRACE_FIRST) s->out[s->n++] = s->now;
        else s->last[s->more++ % TRACE_LAST] = s->now;
    }
    s->now = next;
}

static int steps_end(steps *s) {
    step_add(s, (rt_step){0, 0, 0});
    rt_step *out = s->out;
    int n = s->n;
    if (s->more > TRACE_LAST) out[n++] = (rt_step){0, (int)(s->more - TRACE_LAST), 0};
    for (int64_t i = s->more > TRACE_LAST ? s->more - TRACE_LAST : 0; i < s->more; i++) out[n++] = s->last[i % TRACE_LAST];
    return n;
}

/* Add the steps of `f` and the frames above it. */
static void walk_frames(steps *s, const rt_frame *f, int64_t limit, const char *lo, const char *hi) {
    int outside = 200, locked = 0;
    while (f) {
        const char *p = (const char *)f;
        int gone = limit-- <= 0;
        if (hi && (p < lo || p >= hi)) gone |= ((uintptr_t)p & 7) || outside-- <= 0 || !readable(p, sizeof *f);
        if (gone) {
            step_add(s, (rt_step){0, -1, 0});
            if (s->more) {
                s->more = 0;
                s->n = TRACE_FIRST;
            }
            break;
        }
        step_add(s, (rt_step){f->line, 1, f->spawned});
        if ((f->spawned == RT_IN_SPAWN || f->spawned == RT_IN_START) && !hi) {
            rt_group *g = ((const rt_spawn_frame *)(const void *)f)->group;
            if (!snap_held) {
                pthread_mutex_lock(&snap_lock);
                snap_held = locked = 1;
            }
            if (g && g->snap) {
                for (int i = 0; i < g->snap_n; i++) step_add(s, g->snap[i]);
                break;
            }
        }
        if (hi && p >= lo && p < hi) lo = p - FRAME_SLACK; /* callers are further up the stack */
        f = f->up;
    }
    if (locked) {
        snap_held = 0;
        pthread_mutex_unlock(&snap_lock);
    }
}

/* Write down the calls that led to `at`. The same line several times in a row
 * (recursion) is one step. Keeps the first and the last steps, and looks at
 * `limit` frames at most. With `hi`, this comes from a guess (see `recursion`):
 * frames outside lo..hi are only touched if that can't crash, and spawns end it. */
static int walk(rt_step *out, rt_at at, int64_t limit, const char *lo, const char *hi) {
    if (at.line == 0) return 0;
    steps s = {.out = out};
    s.now = (rt_step){at.line, 1, 0};
    walk_frames(&s, at.up, limit, lo, hi);
    return steps_end(&s);
}

/* Before a parent parks at `}`: keep its trace for its children. */
__attribute__((noinline)) static void snapshot(rt_group *g) {
    pthread_mutex_lock(&snap_lock);
    snap_held = 1;
    if (!g->snap && g->n > 0) {
        rt_step buf[TRACE_MAX];
        steps s = {.out = buf};
        walk_frames(&s, ((const rt_spawn_frame *)g->tasks[0].args)->at.up, 1000, NULL, NULL);
        int n = steps_end(&s);
        rt_step *copy = malloc(sizeof *copy * (size_t)(n ? n : 1));
        if (copy) {
            memcpy(copy, buf, sizeof *copy * (size_t)n);
            g->snap_n = n;
            g->snap = copy;
        }
    }
    snap_held = 0;
    pthread_mutex_unlock(&snap_lock);
}

static const char *routine_at(int line) {
    int lo = 0, hi = rt_place_count;
    while (lo < hi) { /* the last one that starts at or before the line */
        int mid = lo + (hi - lo) / 2;
        if (rt_places[mid].line <= line) lo = mid + 1;
        else hi = mid;
    }
    if (lo == 0 || rt_places[lo - 1].line / RT_FILE_LINES != line / RT_FILE_LINES) return "?";
    return rt_places[lo - 1].name;
}

/* One line of a trace, like "total  shop/cart.rn line 12 (spawn)". */
static void step_text(const rt_step *steps, int n, int i, char *buf, size_t size) {
    const rt_step *s = &steps[i];
    if (s->line == 0) {
        if (s->times < 0) snprintf(buf, size, "...");
        else snprintf(buf, size, "... %d more", s->times);
        return;
    }
    int width = 0, file = s->line / RT_FILE_LINES;
    for (int k = 0; k < n; k++) {
        int w = steps[k].line ? (int)strlen(routine_at(steps[k].line)) : 0;
        if (w > width && w <= 40) width = w;
    }
    char times[40] = "";
    if (s->times < 0) snprintf(times, sizeof times, " (many times)");
    if (s->times > 1) snprintf(times, sizeof times, " (%d times)", s->times);
    snprintf(buf, size, "%-*s  %s line %d%s%s", width, routine_at(s->line), file < rt_files.count ? rt_files.names[file] : "?",
             s->line % RT_FILE_LINES, s->spawned == RT_IN_SPAWN ? " (spawn)" : s->spawned == RT_IN_START ? " (start)" : s->spawned == RT_IN_CLOSURE ? " (closure)" : "", times);
}

static void trace_print(const rt_step *steps, int n) {
    char buf[700];
    for (int i = 0; i < n; i++) {
        step_text(steps, n, i, buf, sizeof buf);
        fprintf(stderr, "  %s\n", buf);
    }
}

static const rt_trace *trace_of(const rt_step *steps, int n) {
    if (n == 0) return NULL;
    rt_trace *t = rt_alloc((int64_t)sizeof *t + n * (int64_t)sizeof *steps);
    t->n = n;
    memcpy(t->steps, steps, (size_t)n * sizeof *steps);
    return t;
}

const rt_trace *rt_trace_here(rt_at at) {
    rt_step steps[TRACE_MAX];
    return trace_of(steps, walk(steps, at, 1000, NULL, NULL));
}

const rt_trace *rt_trace_copy(const rt_trace *t) {
    return t ? trace_of(t->steps, t->n) : NULL;
}

rt_str rt_trace_text(const rt_trace *t) {
    if (!t) return RT_STR("", 0);
    char buf[700];
    int64_t len = 0;
    char *out = rt_alloc((int64_t)t->n * (int64_t)sizeof buf);
    for (int i = 0; i < t->n; i++) {
        step_text(t->steps, t->n, i, buf, sizeof buf);
        if (i) out[len++] = '\n';
        size_t n = strlen(buf);
        memcpy(out + len, buf, n);
        len += (int64_t)n;
    }
    return rt_str_copy((rt_str){out, len});
}

/* ---- crashing ---- */

static _Noreturn void crash(const char *kind, int line) {
    if (cur_jmp) {
        crash_kind = kind;
        crash_line = line;
        siglongjmp(*cur_jmp, 1);
    }
    fflush(stdout);
    char at[300];
    if (line > 0) fprintf(stderr, "crash: %s (%s)\n", kind, place(line, at, sizeof at));
    else fprintf(stderr, "crash: %s\n", kind);
    trace_print(crash_steps, crash_step_count);
    exit(101);
}

_Noreturn void rt_crash(const char *kind, rt_at at) {
    crash_step_count = walk(crash_steps, at, INT64_MAX, NULL, NULL);
    crash(kind, at.line);
}

_Noreturn void rt_crash_again(const char *kind, int line, const rt_trace *trace) {
    crash_step_count = trace ? trace->n : 0;
    if (trace) memcpy(crash_steps, trace->steps, (size_t)trace->n * sizeof *crash_steps);
    crash(kind, line);
}

rt_error rt_crash_error(const rt_task *t) {
    char buf[460], at[300];
    int n = t->crash_line > 0 ? snprintf(buf, sizeof buf, "crash: %s (%s)", t->crash_kind, place(t->crash_line, at, sizeof at))
                              : snprintf(buf, sizeof buf, "crash: %s", t->crash_kind);
    if (n >= (int)sizeof buf) n = (int)sizeof buf - 1;
    char *p = rt_alloc(n);
    memcpy(p, buf, (size_t)n);
    return (rt_error){(rt_str){p, n}, rt_trace_copy(t->trace)};
}

/* The crash's trace, for after the jump. Not from the arena: that may be what
 * ran out of memory. */
static void keep_trace(rt_task *t) {
    size_t size = (size_t)crash_step_count * sizeof *crash_steps;
    t->trace = crash_step_count ? malloc(sizeof(rt_trace) + size) : NULL;
    if (!t->trace) return;
    t->trace->n = crash_step_count;
    memcpy(t->trace->steps, crash_steps, size);
}

/* ---------------------------------------------------------------------------
 * Memory: one arena per routine (decision 5)
 * ------------------------------------------------------------------------- */

struct rt_chunk {
    rt_chunk *next;
    int64_t size;
};

static _Thread_local struct rt_task *cur_task_for_mem;
static _Atomic int64_t main_live, main_peak; /* memory of main (outside any subroutine) */

static void raise_peak(_Atomic int64_t *peak, int64_t now) {
    int64_t p = atomic_load_explicit(peak, memory_order_relaxed);
    while (now > p && !atomic_compare_exchange_weak_explicit(peak, &p, now, memory_order_relaxed, memory_order_relaxed)) {
    }
}

static void account(rt_arena *a, int64_t delta) {
    if (a->owner == RT_NO_OWNER) return;
    if (!a->owner) a->owner = cur_task_for_mem ? (void *)cur_task_for_mem : (void *)&main_live;
    if (a->owner == (void *)&main_live) {
        raise_peak(&main_peak, atomic_fetch_add_explicit(&main_live, delta, memory_order_relaxed) + delta);
        return;
    }
    rt_task *t = a->owner;
    raise_peak(&t->peak_bytes, atomic_fetch_add_explicit(&t->live_bytes, delta, memory_order_relaxed) + delta);
}

static rt_arena root_arena;
static _Thread_local rt_arena *cur_arena;

void *rt_alloc(int64_t size) {
    rt_arena *a = cur_arena;
    if (!a) rt_crash("allocation outside a routine (runtime bug)", RT_NOWHERE);
    size = (size + 15) & ~(int64_t)15;
    if (size == 0) size = 16;
    if (size > a->left) {
        int64_t want = a->next_size ? a->next_size : 4096;
        if (a->next_size < (1 << 20)) a->next_size = want * 2;
        if (want < size) want = size;
        int64_t total = want + (int64_t)sizeof(rt_chunk) + 16;
        rt_chunk *c = malloc((size_t)total);
        if (!c) rt_crash("out of memory", RT_NOWHERE);
        c->size = total;
        account(a, total);
        a->bytes += total;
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

/* Sockets owned by finished arenas and tasks are closed (net.inc). */
atomic_int rt_live_sockets;
static void sockets_close_arena(rt_arena *a);
static void sockets_task_end(rt_task *t, int keep);

void rt_arena_free(rt_arena *a) {
    if (atomic_load(&rt_live_sockets) > 0) sockets_close_arena(a);
    while (a->kids) rt_loop_free(a->kids);
    int64_t freed = a->bytes;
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

/* ROUTINE_LOOP_MEMORY=0 tidies up after every pass, to test exactly that. */
static int64_t loop_min = 256 * 1024;

rt_arena *rt_loop_arena(rt_arena *outer) {
    rt_arena *a = calloc(1, sizeof *a);
    if (!a) rt_crash("out of memory", RT_NOWHERE);
    a->limit = loop_min;
    a->parent = outer;
    a->next = outer->kids;
    if (a->next) a->next->prev = a;
    outer->kids = a;
    return a;
}

void rt_loop_free(rt_arena *a) {
    if (a->prev) a->prev->next = a->next;
    else a->parent->kids = a->next;
    if (a->next) a->next->prev = a->prev;
    rt_arena_free(a);
    free(a);
}

rt_arena *rt_loop_renew(rt_arena *old, rt_arena *fresh) {
    /* The next push or set doubles a list's or map's buffer, which alone takes
     * this to three times what was kept. Staying above that means a tidy-up
     * copies n items only after about n were added. */
    fresh->limit = fresh->bytes * 4 > loop_min ? fresh->bytes * 4 : loop_min;
    rt_loop_free(old);
    return fresh;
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
 * There is no limit on pending tasks: they live on their parents' stacks, and
 * a waiting parent runs its own children first, so deep recursion goes depth
 * first and stays small. Running a new task right away instead would hang
 * when it waits for a later line of the same block.
 * ------------------------------------------------------------------------- */

enum { PENDING = 0, RUNNING = 1, DONE = 2 };
enum { MAX_THREADS = 4096 };
enum { WAIT_READY = 1, WAIT_TIMEOUT, WAIT_CLOSED, WAIT_CANCELLED };

/* `lock` is only for putting workers to sleep and waking them. */
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static int cores = 1;
static int threads; /* worker threads started; with `lock` */
static atomic_long dequeued; /* tasks started, ever */

static _Thread_local rt_task *cur_task;
static atomic_int tree_requested;
static int64_t program_started;
static void print_tree(void);

/* A task's groups list is guarded by its own spin lock: held for a few
 * instructions, and nested only from parent to child. */
static void glock(rt_task *t) {
    int expected = 0;
    while (!atomic_compare_exchange_weak_explicit(&t->glock, &expected, 1, memory_order_acquire, memory_order_relaxed)) expected = 0;
}

static void gunlock(rt_task *t) {
    atomic_store_explicit(&t->glock, 0, memory_order_release);
}
static int debug_tasks; /* ROUTINE_DEBUG: report every subroutine ending */
_Thread_local atomic_int *rt_cancel_flag;

static pthread_mutex_t ilock = PTHREAD_MUTEX_INITIALIZER;

/* Groups whose owner is running one of its children inline, on this chain.
 * The nodes live on the chain's stack; the list goes with it when it parks. */
typedef struct inline_run {
    rt_group *g;
    struct inline_run *next;
} inline_run;
static _Thread_local inline_run *inline_top;
static void snapshot(rt_group *g);

static struct worker *main_worker;
#include "sched.inc"

/* The live tree: running tasks, listed by the worker they run on. A task's
 * run stays on one worker from start to end (it parks and resumes there). */
static void reg_add(rt_task *t) {
    worker *w = cur_worker;
    t->reg_home = w;
    pthread_mutex_lock(&w->reglock);
    t->reg_prev = NULL;
    t->reg_next = w->reg;
    if (w->reg) w->reg->reg_prev = t;
    w->reg = t;
    pthread_mutex_unlock(&w->reglock);
}

static void reg_remove(rt_task *t) {
    worker *w = t->reg_home;
    if (!w) return;
    pthread_mutex_lock(&w->reglock);
    if (t->reg_prev) t->reg_prev->reg_next = t->reg_next;
    else if (w->reg == t) w->reg = t->reg_next;
    if (t->reg_next) t->reg_next->reg_prev = t->reg_prev;
    t->reg_prev = t->reg_next = NULL;
    pthread_mutex_unlock(&w->reglock);
    t->reg_home = NULL;
}


/* Stops a task and, at once, its whole subtree, and wakes each one that is
 * parked so it sees it. */
static void cancel_task(rt_task *t) {
    atomic_store(&t->cancel, 1);
    wake_locked(atomic_load(&t->parked));
    glock(t);
    for (rt_group *g = t->groups; g; g = g->next_group) {
        for (int i = 0; i < g->n; i++) {
            rt_task *k = &g->tasks[i];
            if (!atomic_load_explicit(&k->cancel, memory_order_relaxed) && atomic_load(&k->state) != DONE) cancel_task(k);
        }
    }
    gunlock(t);
}

static void unregister_group(rt_group *g) {
    if (!g->owner) return;
    glock(g->owner);
    rt_group **p = &g->owner->groups;
    while (*p && *p != g) p = &(*p)->next_group;
    if (*p) *p = g->next_group;
    g->next_group = NULL;
    gunlock(g->owner);
}

_Noreturn void rt_cancelled(void) {
    rt_crash("cancelled", RT_NOWHERE);
}

static int64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

/* Sleep up to `ns`; returns 1 early if the current task is cancelled. */
static int sleep_or_cancel(int64_t ns) {
    return sleep_until(now_ns() + ns);
}

void rt_sleep(int64_t ns) {
    if (ns <= 0) return;
    if (sleep_or_cancel(ns)) rt_cancelled();
}

static void stop_started(rt_task *t);

__attribute__((noinline)) static int run_once(rt_task *t) {
    sigjmp_buf jb;
    sigjmp_buf *saved_jmp = cur_jmp;
    inline_run *saved_inline = inline_top; /* a crash jumps past wait_group's frames */
    cur_jmp = &jb;
    t->crashed = 0;
    t->errored = 0;
    free(t->trace);
    t->trace = NULL;
    /* No signal mask is saved (that costs system calls): a stack overflow
     * leaves its signal handler normally and jumps from there (fault_escape). */
    if (sigsetjmp(jb, 0) == 0) {
        t->errored = t->run(t->args);
    } else {
        inline_top = saved_inline;
        t->crashed = 1;
        t->crash_kind = crash_kind;
        t->crash_line = crash_line;
        keep_trace(t);
        inline_top = saved_inline;
        stop_started(t);
        /* The crash skipped the frames that owned this task's groups. */
        glock(t);
        t->groups = NULL;
        gunlock(t);
    }
    cur_jmp = saved_jmp;
    return t->crashed || t->errored;
}

static int is_cancel(rt_task *t) {
    return t->crashed && strcmp(t->crash_kind, "cancelled") == 0;
}

static void profile_record(rt_task *t, int64_t ns);

/* Rarely needed, and kept out of run_task: a parked routine's saved stack
 * holds run_task's frame, so it should be small. */
__attribute__((noinline, cold)) static void say_restart(rt_task *t, int failures) {
    fflush(stdout);
    char at[300];
    if (t->crashed)
        fprintf(stderr, "restart: crash: %s (%s), restart %d of %lld\n", t->crash_kind, place(t->crash_line, at, sizeof at),
                failures, (long long)t->max_restarts);
    if (t->crashed && t->trace) trace_print(t->trace->steps, t->trace->n);
    if (!t->crashed) fprintf(stderr, "restart: returned an error, restart %d of %lld\n", failures, (long long)t->max_restarts);
}

/* Nobody waits for the result of `start`, so its crash is reported here. */
__attribute__((noinline, cold)) static void say_started_crash(rt_task *t) {
    fflush(stdout);
    char at[300];
    flockfile(stderr);
    fprintf(stderr, "crash in %s, run with start: %s (%s)\n", t->name ? t->name : "a routine", t->crash_kind,
            place(t->crash_line, at, sizeof at));
    if (t->trace) trace_print(t->trace->steps, t->trace->n);
    funlockfile(stderr);
}

__attribute__((noinline, cold)) static void say_ended(rt_task *t) {
    char at[300];
    fprintf(stderr, "[routine] task %p ended: %s%s (%s), restarts %d\n", (void *)t, t->crashed ? "crash: " : (t->errored ? "error" : "ok"),
            t->crashed ? t->crash_kind : "", place(t->crash_line, at, sizeof at), t->restarts);
}

__attribute__((noinline)) static void run_task(rt_task *t) {
    int64_t started = now_ns();
    t->started_ns = started;
    reg_add(t);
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
        int again = !is_cancel(t) && (t->policy == RT_ALWAYS || (t->policy == RT_ON_ERROR && failed));
        if (atomic_load(&rt_live_sockets) > 0) sockets_task_end(t, t->keep_sockets && !failed && !again);
        if (is_cancel(t)) break;
        if (!again) break;
        if (failed) {
            failures++;
            if (failures > t->max_restarts) break;
            say_restart(t, failures);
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
    if (debug_tasks) say_ended(t);

    reg_remove(t);
    rt_group *g = t->group;
    if (g->detached && t->crashed && !is_cancel(t)) say_started_crash(t);
    if (g->first_mode && !t->crashed && !t->errored) {
        int none = -1;
        if (atomic_compare_exchange_strong(&g->winner, &none, (int)(t - g->tasks))) {
            for (int i = 0; i < g->n; i++)
                if (&g->tasks[i] != t && atomic_load(&g->tasks[i].state) != DONE) cancel_task(&g->tasks[i]);
        }
    }
    atomic_store(&t->state, DONE);
    if (atomic_fetch_sub(&g->remaining, 1) == 1) wake_locked(atomic_load(&g->waiter));
    atomic_fetch_sub(&g->left, 1); /* the owner may free the group from here on */
}


/* Busy routines never wait, so they could hold every thread while other work
 * is pending. Every 10ms, if work is pending and nothing was picked up since
 * the last check, add a worker. This guarantees progress (at the cost of
 * briefly using more threads than cores). */
static void *monitor(void *unused) {
    (void)unused;
    long seen = -1;
    for (;;) {
        struct timespec ts = {0, 10 * 1000 * 1000};
        nanosleep(&ts, NULL);
        if (atomic_exchange(&tree_requested, 0)) print_tree();
        long now = atomic_load(&dequeued);
        if (atomic_load(&n_pending) > 0 && atomic_load(&n_idle) == 0 && now == seen) {
            pthread_mutex_lock(&lock);
            if (threads < MAX_THREADS) start_worker();
            pthread_mutex_unlock(&lock);
        }
        seen = now;
    }
    return NULL;
}

rt_group *rt_group_new(int n) {
    rt_group *g = calloc(1, sizeof *g + sizeof(rt_task) * (size_t)n);
    if (!g) rt_crash("out of memory", RT_NOWHERE);
    g->tasks = (rt_task *)(g + 1);
    for (int i = 0; i < n; i++) g->tasks[i].arena.next_size = 512; /* most subroutines need little; it doubles */
    g->n = n;
    atomic_store(&g->remaining, n);
    atomic_store(&g->left, n);
    atomic_store(&g->winner, -1);
    g->owner = cur_task;
    if (g->owner) {
        glock(g->owner);
        g->next_group = g->owner->groups;
        g->owner->groups = g;
        if (atomic_load(&g->owner->cancel)) {
            for (int i = 0; i < n; i++) atomic_store_explicit(&g->tasks[i].cancel, 1, memory_order_relaxed);
        }
        gunlock(g->owner);
    }
    return g;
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
    rt_task *t = &g->tasks[i];
    t->run = run;
    t->args = args;
    t->group = g;
    ((rt_spawn_frame *)args)->group = g;
    atomic_store(&t->state, PENDING);
    atomic_fetch_add(&n_pending, 1);
    queue_push(cur_worker, t);
    wake_idle();
}

static void snapshot(rt_group *g);

static void wait_group(rt_group *g) {
    int propagated = 0;
    for (;;) {
        if (!propagated && cur_task && atomic_load(&cur_task->cancel)) {
            /* We were stopped: make sure our children are too, then unwind. */
            for (int i = 0; i < g->n; i++)
                if (atomic_load(&g->tasks[i].state) != DONE) cancel_task(&g->tasks[i]);
            propagated = 1;
        }
        if (atomic_load(&g->remaining) == 0) break;
        rt_task *t = take_own(cur_worker, g);
        if (t) {
            inline_run me = {g, inline_top};
            inline_top = &me;
            run_task(t);
            inline_top = me.next;
            continue;
        }
        /* The rest run elsewhere: park until the last one is done. */
        rt_cont *c = arm();
        atomic_store(&g->waiter, c);
        snapshot(g);
        if (atomic_load(&g->remaining) == 0 || (!propagated && cur_task && atomic_load(&cur_task->cancel))) disarm(c);
        else park(c);
        atomic_store(&g->waiter, NULL);
    }
    /* Finished tasks may still be on their way out of the group. */
    while (atomic_load(&g->left) > 0) sched_yield();
    unregister_group(g);
    if (!propagated && cur_task && atomic_load(&cur_task->cancel)) propagated = 1;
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
    return atomic_load(&g->winner);
}

/* ---- start ---- */

/* Free the started subroutines that are done. */
static void reap(rt_started *st) {
    rt_group **p = &st->list;
    while (*p) {
        rt_group *g = *p;
        if (atomic_load(&g->remaining) == 0 && atomic_load(&g->left) == 0) {
            *p = g->next_started;
            unregister_group(g);
            rt_group_free(g);
        } else {
            p = &g->next_started;
        }
    }
}

void rt_start(rt_started *st, const char *name, int (*run)(void *), void *args, rt_msg *msg, int policy, int64_t max,
              int64_t backoff_min, int64_t backoff_max) {
    reap(st);
    rt_group *g = rt_group_new(1);
    g->detached = 1;
    g->msg = msg;
    rt_set_name(g, 0, name);
    if (policy != RT_NEVER) rt_set_restart(g, 0, policy, max, backoff_min, backoff_max);
    /* The owner goes on and its frames change, so its trace is kept now. */
    rt_spawn_frame *at = args;
    at->group = g;
    pthread_mutex_lock(&snap_lock);
    snap_held = 1;
    rt_step buf[TRACE_MAX];
    steps s = {.out = buf};
    walk_frames(&s, at->at.up, 1000, NULL, NULL);
    int n = steps_end(&s);
    snap_held = 0;
    pthread_mutex_unlock(&snap_lock);
    g->snap = malloc(sizeof *g->snap * (size_t)(n ? n : 1));
    if (g->snap) {
        memcpy(g->snap, buf, sizeof *g->snap * (size_t)n);
        g->snap_n = n;
    }
    g->next_started = st->list;
    st->list = g;
    rt_spawn(g, 0, run, args);
}

void rt_started_wait(rt_started *st) {
    while (st->list) {
        rt_group *g = st->list;
        st->list = g->next_started;
        wait_group(g); /* if this routine was stopped, it unwinds here; the rest are reaped then */
        rt_group_free(g);
    }
}

/* A routine crashed or was stopped: what it started is stopped too, and
 * waited for, since nothing else will. */
static void stop_started(rt_task *t) {
    for (;;) {
        rt_group *g = NULL;
        glock(t);
        for (rt_group **p = &t->groups; *p; p = &(*p)->next_group) {
            if ((*p)->detached) {
                g = *p;
                *p = g->next_group;
                g->next_group = NULL;
                break;
            }
        }
        gunlock(t);
        if (!g) return;
        g->owner = NULL; /* unlinked already */
        if (atomic_load(&g->tasks[0].state) != DONE) cancel_task(&g->tasks[0]);
        rt_task *own = take_own(cur_worker, g); /* never started: nothing to run */
        if (own) {
            atomic_store(&own->state, DONE);
            atomic_fetch_sub(&g->remaining, 1);
            atomic_fetch_sub(&g->left, 1);
        }
        while (atomic_load(&g->remaining) > 0) {
            rt_cont *c = arm();
            atomic_store(&g->waiter, c);
            if (atomic_load(&g->remaining) == 0) disarm(c);
            else park(c);
            atomic_store(&g->waiter, NULL);
        }
        while (atomic_load(&g->left) > 0) sched_yield();
        rt_group_free(g);
    }
}

void rt_group_free(rt_group *g) {
    if (!g) return;
    if (g->msg) {
        rt_msg_free(g->msg);
        g->msg = NULL;
    }
    for (int i = 0; i < g->n; i++) {
        rt_arena_free(&g->tasks[i].arena);
        free(g->tasks[i].trace);
        g->tasks[i].trace = NULL;
    }
    pthread_mutex_lock(&snap_lock);
    free(g->snap);
    g->snap = NULL;
    pthread_mutex_unlock(&snap_lock);
    free(g);
}

/* ---------------------------------------------------------------------------
 * Inboxes
 * ------------------------------------------------------------------------- */

rt_inbox *rt_inbox_new(int64_t cap, rt_at line) {
    if (cap < 1) rt_crash("inbox size must be at least 1", line);
    rt_inbox *ib = calloc(1, sizeof *ib);
    if (!ib) rt_crash("out of memory", line);
    ib->cap = cap;
    return ib;
}

rt_msg *rt_msg_new(void) {
    rt_msg *m = calloc(1, sizeof *m);
    if (!m) rt_crash("out of memory", RT_NOWHERE);
    m->arena.owner = RT_NO_OWNER;
    m->arena.next_size = 64; /* most messages are small, and there can be many */
    return m;
}

void rt_msg_free(rt_msg *m) {
    rt_arena_free(&m->arena);
    free(m);
}

/* Routines waiting on an inbox, to receive or to send. A waiter is on the
 * heap: the routine's stack is reused while it is parked. Guarded by ilock. */
typedef struct rt_waiter {
    rt_cont *c;
    struct rt_waiter *prev, *next;
    struct rt_waiter **list;
} rt_waiter;

static void waiter_add(rt_waiter **list, rt_waiter *w, rt_cont *c) {
    w->c = c;
    w->list = list;
    w->prev = NULL;
    w->next = *list;
    if (*list) (*list)->prev = w;
    *list = w;
}

static void waiter_remove(rt_waiter *w) {
    if (!w->list) return;
    if (w->prev) w->prev->next = w->next;
    else *w->list = w->next;
    if (w->next) w->next->prev = w->prev;
    w->list = NULL;
}

/* Wake one waiter of a list (it takes itself off), or all of them. */
static void wake_waiters(rt_waiter **list, int all) {
    while (*list) {
        rt_waiter *w = *list;
        waiter_remove(w);
        rt_wake(w->c);
        if (!all) return;
    }
}

void rt_inbox_send(rt_inbox *ib, rt_msg *m, rt_at line) {
    rt_waiter me = {0}, *w = NULL;
    pthread_mutex_lock(&ilock);
    for (;;) {
        if (ib->closed) {
            if (w) waiter_remove(w);
            pthread_mutex_unlock(&ilock);
            free(w);
            rt_msg_free(m);
            rt_crash("send on closed inbox", line);
        }
        if (ib->count < ib->cap) break;
        if (rt_is_cancelled()) {
            if (w) waiter_remove(w);
            if (ib->count < ib->cap) wake_waiters((rt_waiter **)&ib->senders, 0);
            pthread_mutex_unlock(&ilock);
            free(w);
            rt_msg_free(m);
            rt_cancelled();
        }
        if (!w && !(w = calloc(1, sizeof *w))) {
            pthread_mutex_unlock(&ilock);
            rt_crash("out of memory", line);
        }
        (void)me;
        rt_cont *c = arm();
        waiter_remove(w);
        waiter_add((rt_waiter **)&ib->senders, w, c);
        if (rt_is_cancelled()) { /* stopped just now: the top of the loop sees it */
            disarm(c);
            continue;
        }
        pthread_mutex_unlock(&ilock);
        park(c);
        pthread_mutex_lock(&ilock);
        waiter_remove(w);
    }
    if (w) waiter_remove(w);
    m->next = NULL;
    if (ib->tail) ib->tail->next = m;
    else ib->head = m;
    ib->tail = m;
    ib->count++;
    wake_waiters((rt_waiter **)&ib->receivers, 0);
    if (ib->count < ib->cap) wake_waiters((rt_waiter **)&ib->senders, 0); /* room for another */
    pthread_mutex_unlock(&ilock);
    free(w);
}

/* Call with `ilock` held and a message present. */
static rt_msg *pop(rt_inbox *ib) {
    rt_msg *m = ib->head;
    ib->head = m->next;
    if (!ib->head) ib->tail = NULL;
    ib->count--;
    m->next = NULL;
    wake_waiters((rt_waiter **)&ib->senders, 0);
    if (ib->count > 0 || ib->closed) wake_waiters((rt_waiter **)&ib->receivers, 0); /* more for someone else */
    return m;
}

int rt_first(rt_inbox **ibs, int n, int64_t timeout_ns, rt_msg **out) {
    int64_t deadline = timeout_ns >= 0 ? now_ns() + timeout_ns : -1;
    int result = -1;
    rt_waiter *ws = NULL;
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
            else wake_waiters((rt_waiter **)&ibs[ready]->receivers, 1); /* closed: everyone */
            result = ready;
            break;
        }
        if (deadline >= 0 && now_ns() >= deadline) break;
        if (rt_is_cancelled()) {
            if (ws)
                for (int i = 0; i < n; i++) waiter_remove(&ws[i]);
            pthread_mutex_unlock(&ilock);
            free(ws);
            rt_cancelled();
        }
        if (!ws && !(ws = calloc((size_t)n, sizeof *ws))) {
            pthread_mutex_unlock(&ilock);
            rt_crash("out of memory", RT_NOWHERE);
        }
        rt_cont *c = arm();
        for (int i = 0; i < n; i++) {
            waiter_remove(&ws[i]);
            waiter_add((rt_waiter **)&ibs[i]->receivers, &ws[i], c);
        }
        if (rt_is_cancelled()) { /* stopped just now: the top of the loop sees it */
            disarm(c);
            continue;
        }
        pthread_mutex_unlock(&ilock);
        if (deadline >= 0) timer_add(deadline, c);
        park(c);
        pthread_mutex_lock(&ilock);
        for (int i = 0; i < n; i++) waiter_remove(&ws[i]);
    }
    if (ws)
        for (int i = 0; i < n; i++) waiter_remove(&ws[i]);
    pthread_mutex_unlock(&ilock);
    free(ws);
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
    wake_waiters((rt_waiter **)&ib->receivers, 1);
    wake_waiters((rt_waiter **)&ib->senders, 1);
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
    profile_start();
    debug_tasks = getenv("ROUTINE_DEBUG") != NULL;
    const char *lm = getenv("ROUTINE_LOOP_MEMORY");
    if (lm) loop_min = atoll(lm);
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

/* Building up a text in a loop, `s = "$s..."`, would copy all of it on every
 * pass. So an arena remembers the long texts it made last. When one of them is
 * extended again it gets room to grow, and later additions go right behind it.
 * Nobody can see those bytes: every other holder of the text has its own
 * length. Only the latest version can grow in place, so two additions to the
 * same text never share space. */
enum { GROWERS = 8, GROW_MIN = 64 };
struct rt_grower {
    const char *ptr;
    int64_t len, cap, used; /* `used`: when, to replace the oldest */
};

rt_str rt_str_concat(int64_t n, const rt_str *parts) {
    int64_t len = 0;
    for (int64_t i = 0; i < n; i++) len += parts[i].len;
    if (len < GROW_MIN) {
        char *p = rt_alloc(len);
        for (int64_t i = 0, at = 0; i < n; at += parts[i].len, i++) memcpy(p + at, parts[i].ptr, (size_t)parts[i].len);
        return (rt_str){p, len};
    }
    rt_arena *a = cur_arena;
    if (a && !a->growers) {
        rt_grower *g = rt_alloc(GROWERS * (int64_t)sizeof *g);
        memset(g, 0, GROWERS * sizeof *g);
        a->growers = g;
    }
    if (!a) rt_crash("allocation outside a routine (runtime bug)", RT_NOWHERE);
    rt_grower *g = NULL, *oldest = a->growers;
    for (int i = 0; i < GROWERS; i++) {
        rt_grower *x = &a->growers[i];
        if (x->ptr && x->ptr == parts[0].ptr && x->len == parts[0].len) g = x;
        if (x->used < oldest->used) oldest = x;
    }
    int64_t first = 0;
    char *p;
    if (g && len <= g->cap) {
        p = (char *)(uintptr_t)g->ptr; /* this arena made it, with room behind */
        first = 1;
    } else {
        int64_t cap = g ? len * 2 : len;
        p = rt_alloc(cap);
        if (!g) g = oldest;
        g->cap = cap;
    }
    int64_t at = first ? parts[0].len : 0;
    for (int64_t i = first; i < n; at += parts[i].len, i++) memcpy(p + at, parts[i].ptr, (size_t)parts[i].len);
    g->ptr = p;
    g->len = len;
    g->used = ++a->grown;
    return (rt_str){p, len};
}

rt_error rt_arith_error(int code) {
    switch (code) {
    case 1: return (rt_error){RT_STR("overflow", 8), NULL};
    case 2: return (rt_error){RT_STR("division by zero", 16), NULL};
    case 3: return (rt_error){RT_STR("negative exponent", 17), NULL};
    case 4: return (rt_error){RT_STR("the result is not a number", 26), NULL};
    default: return (rt_error){RT_STR("", 0), NULL};
    }
}

void rt_report_error(rt_error e) {
    fflush(stdout);
    fputs("error: ", stderr);
    fwrite(e.msg.ptr, 1, (size_t)e.msg.len, stderr);
    fputc('\n', stderr);
    if (e.trace) trace_print(e.trace->steps, e.trace->n);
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
    int64_t peak = atomic_load(&t->peak_bytes);
    prof_add(t->name ? t->name : "<unnamed>", ns, peak, t->restarts, t->crashed || t->errored);
}

static void profile_write(void) {
    int64_t peak = atomic_load(&main_peak);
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
    if (!p) rt_crash("out of memory", RT_NOWHERE);
    memcpy(p, s.ptr, (size_t)s.len);
    p[s.len] = 0;
    return p;
}

static int has_nul(rt_str s) {
    return memchr(s.ptr, 0, (size_t)s.len) != NULL;
}

/* The absolute path the system would really reach for `in`: symlinks are
 * followed step by step, and `..` leaves the folder a link led to, as the
 * system does it. Parts that don't exist yet are kept as written. With
 * `keep_last`, a link at the very end is not followed (for removing it).
 * NULL if there are too many links or the path is too long. Caller frees. */
static char *resolve_path(const char *in, int keep_last) {
    enum { MAX = 4096 };
    char out[MAX], rest[MAX * 2], link[MAX];
    size_t len = 0;
    int links = 0;
    out[0] = 0;
    if (in[0] != '/' && !getcwd(out, sizeof out)) return NULL;
    len = strcmp(out, "/") == 0 ? 0 : strlen(out);
    if (strlen(in) >= MAX) return NULL;
    strcpy(rest, in);
    for (char *p = rest;;) {
        while (*p == '/') p++;
        if (!*p) break;
        size_t n = strcspn(p, "/");
        char *next = p + n;
        if (n == 1 && p[0] == '.') {
            p = next;
            continue;
        }
        if (n == 2 && p[0] == '.' && p[1] == '.') {
            while (len > 0 && out[--len] != '/') {
            }
            p = next;
            continue;
        }
        if (len + n + 2 > MAX) return NULL;
        size_t before = len;
        out[len++] = '/';
        memcpy(out + len, p, n);
        len += n;
        out[len] = 0;
        p = next;
        ssize_t l = keep_last && !*p ? -1 : readlink(out, link, sizeof link - 1);
        if (l < 0) continue; /* not a link, or not there yet */
        link[l] = 0;
        size_t left = strlen(p);
        if (++links > 40 || (size_t)l + left + 2 > sizeof rest) return NULL;
        memmove(rest + l, p, left + 1);
        memcpy(rest, link, (size_t)l);
        p = rest;
        len = link[0] == '/' ? 0 : before;
    }
    if (len == 0) out[len++] = '/';
    out[len] = 0;
    /* No links are left, but the disk may ignore case: use its spelling. */
    for (size_t cut = len; cut > 0 && !(keep_last && cut == len); cut--) {
        if (cut != len && out[cut] != '/') continue;
        char saved = out[cut], *real;
        out[cut] = 0;
        real = realpath(out, NULL);
        out[cut] = saved;
        if (!real) continue;
        size_t size = strlen(real) + (len - cut) + 1;
        char *r = malloc(size);
        if (!r) rt_crash("out of memory", RT_NOWHERE);
        snprintf(r, size, "%s%s", strcmp(real, "/") == 0 && out[cut] ? "" : real, out + cut);
        free(real);
        return r;
    }
    return strdup(out);
}

/* Is `path`, already resolved, the pattern's path or below it? */
static int path_allowed(const char *pattern, const char *path) {
    char *a = resolve_path(pattern, 0);
    if (!a) return 0;
    size_t al = strlen(a);
    int ok = strcmp(a, path) == 0 || strcmp(a, "/") == 0 || (strncmp(a, path, al) == 0 && path[al] == '/');
    free(a);
    return ok;
}

static int host_allowed(const char *pattern, const char *host, int64_t port) {
    char pat[512];
    snprintf(pat, sizeof pat, "%s", pattern);
    char *colon = strrchr(pat, ':');
    if (colon) {
        *colon = 0;
        const char *pp = colon + 1;
        /* port -1: any port will do (DNS lookups). */
        if (port >= 0 && strcmp(pp, "*") != 0 && strtoll(pp, NULL, 10) != port) return 0;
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
    case RT_CAP_NET_LISTEN: return "net.listen";
    case RT_CAP_PROC: return "proc";
    default: return "env";
    }
}

/* Do `caps` allow `kind` on `what` (a path, `host:port`, command or name)? */
static int allowed(const rt_caps *caps, int kind, const char *what, const char *host, int64_t port) {
    if (!caps || caps->n < 0) return 1;
    for (int i = 0; i < caps->n; i++) {
        const rt_cap *c = &caps->caps[i];
        if (c->kind != kind) continue;
        if (!c->pattern) return 1;
        int ok;
        if (kind == RT_CAP_FS_READ || kind == RT_CAP_FS_WRITE) ok = path_allowed(c->pattern, what);
        else if (kind == RT_CAP_NET || kind == RT_CAP_NET_LISTEN) ok = host_allowed(c->pattern, host, port);
        else ok = strcmp(c->pattern, what) == 0;
        if (ok) return 1;
    }
    return 0;
}

_Noreturn static void deny(int kind, const char *what, rt_at line) {
    size_t n = strlen(what) + 64;
    char *msg = malloc(n); /* kept: the crash text outlives this frame */
    if (!msg) rt_crash("out of memory", line);
    snprintf(msg, n, "capability denied: %s %s", cap_name(kind), what);
    rt_crash(msg, line);
}

static void require(const rt_caps *caps, int kind, const char *what, const char *host, int64_t port, rt_at line) {
    if (!allowed(caps, kind, what, host, port)) deny(kind, what, line);
}

static rt_error error_text(const char *fmt, const char *a, const char *b) {
    char buf[1024];
    int n = snprintf(buf, sizeof buf, fmt, a, b);
    if (n >= (int)sizeof buf) n = (int)sizeof buf - 1;
    return (rt_error){copy_out(buf, n), NULL};
}

/* ---------------------------------------------------------------------------
 * std.fs
 * ------------------------------------------------------------------------- */

/* Check a path argument. Returns it (free it) for messages, and in *real the
 * path to open: for limited routines the very path that was checked. */
static char *checked_path(rt_str path, int kind, int keep_last, const rt_caps *caps, rt_at line, const char **real) {
    if (has_nul(path)) rt_crash("path contains a NUL byte", line);
    char *p = cstr(path);
    *real = p;
    if (!caps || caps->n < 0) return p;
    char *r = resolve_path(p, keep_last);
    if (!r || !allowed(caps, kind, r, NULL, 0)) {
        free(r);
        deny(kind, p, line);
    }
    *real = rt_str_concat(2, (rt_str[]){{r, (int64_t)strlen(r)}, {"", 1}}).ptr;
    free(r);
    return p;
}

int rt_fs_read(rt_str path, rt_str *out, rt_error *err, const rt_caps *caps, rt_at line) {
    const char *real;
    char *p = checked_path(path, RT_CAP_FS_READ, 0, caps, line, &real);
    FILE *f = fopen(real, "rb");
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

/* Open a file whose size means something: not a folder, a pipe or a device. */
static int open_sized(const char *real, const char *shown, int64_t *size, rt_error *err) {
    /* NONBLOCK so that a named pipe doesn't wait for a writer; files ignore it. */
    int fd = open(real, O_RDONLY | O_CLOEXEC | O_NONBLOCK);
    struct stat st;
    if (fd < 0 || fstat(fd, &st) != 0) {
        *err = error_text("cannot read %s: %s", shown, strerror(errno));
    } else if (!S_ISREG(st.st_mode)) {
        *err = error_text("cannot read %s: %s", shown, "not a regular file");
    } else {
        *size = (int64_t)st.st_size;
        return fd;
    }
    if (fd >= 0) close(fd);
    return -1;
}

int rt_fs_size(rt_str path, int64_t *out, rt_error *err, const rt_caps *caps, rt_at line) {
    const char *real;
    char *p = checked_path(path, RT_CAP_FS_READ, 0, caps, line, &real);
    int fd = open_sized(real, p, out, err);
    if (fd >= 0) close(fd);
    free(p);
    return fd < 0;
}

int rt_fs_read_at(rt_str path, int64_t start, int64_t size, rt_bytes *out, rt_error *err, const rt_caps *caps, rt_at line) {
    if (start < 0 || size < 0) rt_crash("read_at needs a start and a size of 0 or more", line);
    const char *real;
    char *p = checked_path(path, RT_CAP_FS_READ, 0, caps, line, &real);
    int64_t total = 0, len = 0;
    int fd = open_sized(real, p, &total, err);
    if (fd < 0) {
        free(p);
        return 1;
    }
    int64_t want = start >= total ? 0 : total - start < size ? total - start : size;
    uint8_t *buf = rt_alloc(want);
    int failed = 0;
    while (len < want) {
        /* macOS refuses to read more than 2 GB at once. */
        size_t n = (size_t)(want - len < (1 << 30) ? want - len : (1 << 30));
        ssize_t got = pread(fd, buf + len, n, (off_t)(start + len));
        if (got < 0 && errno == EINTR) continue;
        if (got < 0) *err = error_text("cannot read %s: %s", p, strerror(errno));
        failed = got < 0;
        if (got <= 0) break; /* 0: the file got shorter meanwhile */
        len += got;
    }
    close(fd);
    free(p);
    *out = (rt_bytes){buf, len};
    return failed;
}

int rt_fs_write(rt_str path, rt_str data, rt_error *err, const rt_caps *caps, rt_at line) {
    const char *real;
    char *p = checked_path(path, RT_CAP_FS_WRITE, 0, caps, line, &real);
    FILE *f = fopen(real, "wb");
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

int rt_fs_remove(rt_str path, rt_error *err, const rt_caps *caps, rt_at line) {
    const char *real;
    char *p = checked_path(path, RT_CAP_FS_WRITE, 1, caps, line, &real);
    int failed = remove(real) != 0;
    if (failed) *err = error_text("cannot remove %s: %s", p, strerror(errno));
    free(p);
    return failed;
}

bool rt_fs_exists(rt_str path, const rt_caps *caps, rt_at line) {
    const char *real;
    char *p = checked_path(path, RT_CAP_FS_READ, 0, caps, line, &real);
    struct stat st;
    bool ok = stat(real, &st) == 0;
    free(p);
    return ok;
}

static int cmp_str(const void *a, const void *b) {
    const rt_str *x = a, *y = b;
    int64_t n = x->len < y->len ? x->len : y->len;
    int c = memcmp(x->ptr, y->ptr, (size_t)n);
    return c ? c : (x->len > y->len) - (x->len < y->len);
}

int rt_fs_list(rt_str path, rt_strs *out, rt_error *err, const rt_caps *caps, rt_at line) {
    const char *real;
    char *p = checked_path(path, RT_CAP_FS_READ, 0, caps, line, &real);
    DIR *d = opendir(real);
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

typedef struct {
    char *host, *path, port[16];
    const char *why;
    int fd, failed, err;
    char *buf;
    int64_t len;
} get_job;

/* net.get's connection, on a helper thread (it blocks). */
static void get_on_helper(void *arg) {
    get_job *j = arg;
    struct addrinfo hints = {0}, *res = NULL;
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    int gai = getaddrinfo(j->host, j->port, &hints, &res);
    int fd = -1;
    if (gai != 0) {
        j->why = gai_strerror(gai);
    } else {
        for (struct addrinfo *a = res; a; a = a->ai_next) {
            fd = socket(a->ai_family, a->ai_socktype, a->ai_protocol);
            if (fd < 0) continue;
            struct timeval tv = {30, 0};
            setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
            setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
            if (connect(fd, a->ai_addr, a->ai_addrlen) == 0) break;
            j->why = strerror(errno);
            close(fd);
            fd = -1;
        }
        freeaddrinfo(res);
    }
    j->fd = fd;
    if (fd < 0) return;
    char req[2048];
    int rn = snprintf(req, sizeof req, "GET %s HTTP/1.0\r\nHost: %s\r\nConnection: close\r\n\r\n",
                      j->path[0] ? j->path : "/", j->host);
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
    j->err = errno;
    close(fd);
    j->failed = failed;
    j->buf = buf;
    j->len = len;
}

int rt_net_get(rt_str host_s, int64_t port, rt_str path_s, rt_str *out, rt_error *err, const rt_caps *caps, rt_at line) {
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

    get_job *j = calloc(1, sizeof *j);
    if (!j) rt_crash("out of memory", line);
    j->host = host;
    j->path = path;
    snprintf(j->port, sizeof j->port, "%s", portstr);
    rt_blocking(get_on_helper, j);
    if (j->fd < 0) {
        *err = error_text("cannot connect to %s: %s", what, j->why ? j->why : "no address");
        free(j);
        free(host);
        free(path);
        return 1;
    }
    int failed = j->failed;
    char *buf = j->buf;
    int64_t len = j->len;
    errno = j->err;
    free(j);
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

typedef struct {
    int fd;
    pid_t pid;
    char *buf;
    int64_t len;
    int status;
} proc_job;

/* A command's output and exit, on a helper thread (it blocks). */
static void proc_on_helper(void *arg) {
    proc_job *j = arg;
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
        ssize_t got = read(j->fd, buf + len, (size_t)(cap - len));
        if (got < 0 && errno == EINTR) continue;
        if (got <= 0) break;
        len += got;
    }
    close(j->fd);
    int status = 0;
    while (waitpid(j->pid, &status, 0) < 0 && errno == EINTR) {
    }
    j->buf = buf;
    j->len = len;
    j->status = status;
}

int rt_proc_run(rt_str cmd_s, rt_strs args, rt_str *out, rt_error *err, const rt_caps *caps, rt_at line) {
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
        proc_job *j = calloc(1, sizeof *j);
        if (!j) rt_crash("out of memory", line);
        j->fd = fds[0];
        j->pid = pid;
        rt_blocking(proc_on_helper, j);
        char *buf = j->buf;
        int64_t len = j->len;
        int status = j->status;
        free(j);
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

int rt_env_get(rt_str name_s, rt_str *out, const rt_caps *caps, rt_at line) {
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
rt_strs rt_str_split(rt_str s, rt_str sep, rt_at line) {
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
    return (rt_error){copy_out(buf, n), NULL};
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
        *err = (rt_error){copy_out(buf, n), NULL};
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

/* The fault handler isn't told which routine ran. But the frames of the calls
 * are somewhere on the stack, each pointing at one further up. Look for such a
 * chain a quarter of the way up, where the recursion has been for long. */
#if defined(__has_attribute)
#if __has_attribute(no_sanitize)
__attribute__((no_sanitize("address", "thread", "undefined")))
#endif
#endif
static int recursion(rt_step *out) {
    enum { LINKS = 50 };
    if (stack_len < 1 << 20) return 0;
    const char *hi = cur_task || !main_hi || stack_hi > main_hi ? stack_hi : main_hi;
    const char *from = (const char *)(((uintptr_t)stack_hi - stack_len / 4 * 3) & ~(uintptr_t)15);
    for (const char *p = from; p < from + (1 << 18); p += 8) {
        const rt_frame *f = (const rt_frame *)(const void *)p;
        int ok = 0;
        while (ok < LINKS && (f->spawned == 0 || f->spawned == RT_IN_CLOSURE) && f->line > 0 && f->up != f &&
               (const char *)f->up > (const char *)f - FRAME_SLACK && (const char *)f->up > from - FRAME_SLACK &&
               (const char *)f->up < hi - sizeof *f && ((uintptr_t)f->up & 7) == 0)
            f = f->up, ok++;
        const char *end = (const char *)f;
        f = (const rt_frame *)(const void *)p;
        if (ok < LINKS || end < p + LINKS) continue; /* it must get somewhere */
        f = f->up; /* `p` may be a leftover copy; what it points to is a real frame */
        int n = walk(out, (rt_at){f->up, f->line}, (int64_t)(stack_len / sizeof *f), from - FRAME_SLACK, hi - sizeof *f);
        /* It started above the end of the stack, so the numbers are too low. */
        for (int i = 0; i < n; i++)
            if (out[i].line && out[i].times > LINKS) out[i].times = -1;
        return n;
    }
    return 0;
}

static void say(const char *msg) {
    ssize_t r = write(2, msg, strlen(msg));
    (void)r;
}

static _Thread_local char *alt_top; /* top of this thread's signal stack */

/* Where a stack overflow goes after its signal handler returns: on the signal
 * stack, which the system no longer counts as in use, with signals as they
 * were. From here it is an ordinary crash. */
static void fault_escape(void) {
    siglongjmp(*cur_jmp, 1);
}

/* Make the handler return into fault_escape. Returns 0 where that isn't known. */
static int escape_to(void *ctx) {
    ucontext_t *uc = ctx;
    uintptr_t sp = ((uintptr_t)alt_top - 256) & ~(uintptr_t)15;
#if defined(__APPLE__) && defined(__aarch64__)
#if defined(__DARWIN_OPAQUE_ARM_THREAD_STATE64) && __DARWIN_OPAQUE_ARM_THREAD_STATE64
    arm_thread_state64_set_pc_fptr(uc->uc_mcontext->__ss, fault_escape);
    arm_thread_state64_set_sp(uc->uc_mcontext->__ss, sp);
#else
    uc->uc_mcontext->__ss.__pc = (uint64_t)(uintptr_t)fault_escape;
    uc->uc_mcontext->__ss.__sp = sp;
#endif
    return 1;
#elif defined(__APPLE__) && defined(__x86_64__)
    uc->uc_mcontext->__ss.__rip = (uint64_t)(uintptr_t)fault_escape;
    uc->uc_mcontext->__ss.__rsp = sp - 8; /* as if called */
    return 1;
#elif defined(__linux__) && defined(__aarch64__)
    uc->uc_mcontext.pc = (uintptr_t)fault_escape;
    uc->uc_mcontext.sp = sp;
    return 1;
#elif defined(__linux__) && defined(__x86_64__)
    uc->uc_mcontext.gregs[REG_RIP] = (greg_t)(uintptr_t)fault_escape;
    uc->uc_mcontext.gregs[REG_RSP] = (greg_t)(sp - 8);
    return 1;
#else
    (void)uc, (void)sp;
    return 0;
#endif
}

static void on_fault(int sig, siginfo_t *info, void *ctx) {
    char *addr = info->si_addr;
    /* The guard region sits below the stack; allow some slack either side. */
    int overflow = stack_hi && addr <= stack_hi && addr + stack_len + (1u << 20) >= stack_hi;
    if (overflow && cur_jmp && alt_top) {
        crash_step_count = recursion(crash_steps);
        crash_kind = "stack overflow";
        crash_line = 0;
        if (escape_to(ctx)) return;
    }
    if (overflow) {
        /* Unless it was printing when the stack ran out. */
        if (ftrylockfile(stdout) == 0) fflush(stdout);
        say("crash: stack overflow\n");
        int n = recursion(crash_steps);
        char buf[700];
        for (int i = 0; i < n; i++) {
            step_text(crash_steps, n, i, buf, sizeof buf);
            say("  ");
            say(buf);
            say("\n");
        }
        _exit(101);
    }
    say(sig == SIGBUS ? "crash: bus error (a bug in the Routine runtime)\n"
                      : "crash: memory fault (a bug in the Routine runtime)\n");
    _exit(101);
}

static pthread_once_t fault_once = PTHREAD_ONCE_INIT;

static void install_fault_handler(void) {
#ifdef RT_TSAN
    return; /* ThreadSanitizer uses memory faults itself; stack overflows aren't tested under it */
#endif
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = on_fault;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGSEGV, &sa, NULL);
    sigaction(SIGBUS, &sa, NULL);
}

/* A worker's routines run on its run stack: that is the stack to guard. */
static void stack_guard_run(worker *w) {
    stack_hi = w->top;
    stack_len = (size_t)(w->top - w->lo);
    size_t alt_size = 64 * 1024;
    void *alt = malloc(alt_size); /* lives as long as the thread */
    if (alt) {
        alt_top = (char *)alt + alt_size;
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
    /* Every worker's list, each under its own lock. Tasks may end meanwhile;
     * their records stay valid until their parent passes the closing brace,
     * which waits for them to leave the list. */
    int nw = atomic_load(&n_workers), n = 0, cap = 64, i;
    if (nw > MAX_THREADS) nw = MAX_THREADS;
    tree_row *rows = malloc(sizeof *rows * (size_t)cap);
    if (!rows) return;
    for (int k = 0; k < nw; k++) {
        worker *w = all_workers[k];
        if (!w) continue;
        pthread_mutex_lock(&w->reglock);
        for (rt_task *t = w->reg; t; t = t->reg_next) {
            if (n == cap) {
                tree_row *more = realloc(rows, sizeof *rows * (size_t)(cap *= 2));
                if (!more) break;
                rows = more;
            }
            rows[n++] = (tree_row){t, t->group ? t->group->owner : NULL, t->name ? t->name : "<closure>", t->started_ns,
                                   atomic_load(&t->live_bytes), atomic_load(&t->restarts)};
        }
        pthread_mutex_unlock(&w->reglock);
    }
    int64_t main_mem = atomic_load(&main_live);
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

void *rt_list_grow(void *ptr, int64_t len, int64_t cap, int64_t more, int64_t elem, int64_t *new_cap) {
    if (more == 0 && len > 0) {
        *new_cap = cap;
        return ptr;
    }
    if (cap - len >= more && cap > 0) {
        list_hdr *h = (list_hdr *)ptr - 1;
        int64_t expect = len;
        if (atomic_compare_exchange_strong(&h->used, &expect, len + more)) {
            *new_cap = cap;
            return ptr;
        }
    }
    int64_t n = len + more < 5 ? 8 : (len + more - 1) * 2;
    list_hdr *h = rt_alloc((int64_t)sizeof(list_hdr) + n * elem);
    atomic_store(&h->used, len + more);
    void *data = h + 1;
    if (len) memcpy(data, ptr, (size_t)(len * elem));
    *new_cap = n;
    return data;
}

#include "net.inc"
#include "icmp.inc"
#include "json.inc"
#include "float.inc"
#include "map.inc"

/* ---------------------------------------------------------------------------
 * Standard input, line by line
 *
 * One buffer for the whole program, so routines that read at the same time each
 * get whole lines. Nobody holds the lock while waiting for input.
 * ------------------------------------------------------------------------- */

static pthread_mutex_t in_lock = PTHREAD_MUTEX_INITIALIZER;
static char *in_buf;
static size_t in_at, in_len, in_cap, in_seen; /* `in_seen`: no newline before this */
static int in_end;

int rt_io_in(rt_str *out, rt_error *err, rt_at line) {
    (void)err;
    fflush(stdout); /* show a question before waiting for the answer */
    for (;;) {
        if (rt_is_cancelled()) rt_cancelled(); /* leave the line for the next one */
        pthread_mutex_lock(&in_lock);
        char *nl = in_len > in_seen ? memchr(in_buf + in_seen, '\n', in_len - in_seen) : NULL;
        struct pollfd p = {0, POLLIN, 0};
        if (!nl && !in_end && poll(&p, 1, 0) != 0) {
            in_seen = in_len;
            if (in_at > 0 && in_at >= in_cap / 2) {
                memmove(in_buf, in_buf + in_at, in_len - in_at);
                in_len -= in_at;
                in_seen -= in_at;
                in_at = 0;
            }
            if (in_cap - in_len < 4096) {
                size_t cap = in_cap ? in_cap * 2 : 65536;
                char *b = realloc(in_buf, cap);
                if (!b) {
                    pthread_mutex_unlock(&in_lock);
                    rt_crash("out of memory", line);
                }
                in_buf = b;
                in_cap = cap;
            }
            ssize_t n = read(0, in_buf + in_len, in_cap - in_len);
            if (n > 0) in_len += (size_t)n;
            else if (n == 0 || errno == EBADF) in_end = 1; /* EBADF: started without stdin */
            else if (errno != EINTR && errno != EAGAIN) {
                char why[200];
                snprintf(why, sizeof why, "cannot read stdin: %s", strerror(errno));
                pthread_mutex_unlock(&in_lock);
                static _Thread_local char kept[200];
                memcpy(kept, why, sizeof kept);
                rt_crash(kept, line);
            }
            pthread_mutex_unlock(&in_lock);
            continue;
        }
        if (nl || (in_end && in_len > in_at)) {
            size_t end = nl ? (size_t)(nl - in_buf) : in_len, len = end - in_at;
            if (nl && len > 0 && in_buf[end - 1] == '\r') len--;
            *out = copy_out(in_buf + in_at, (int64_t)len);
            in_at = in_seen = nl ? end + 1 : in_len;
            pthread_mutex_unlock(&in_lock);
            return 0;
        }
        int end = in_end;
        pthread_mutex_unlock(&in_lock);
        if (end) return 2;
        wait_fd(0, NULL, POLLIN, -1); /* parks; being stopped wakes it */
    }
}
