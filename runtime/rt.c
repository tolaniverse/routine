#include "rt.h"

#include <inttypes.h>
#include <pthread.h>
#include <setjmp.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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

static void arena_free(rt_arena *a) {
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
 * Worker threads (one per extra core) take pending tasks from a shared LIFO
 * list. A routine waiting at the end of a `spawn` block never just sleeps:
 * it first runs its own pending subroutines, then helps with any other
 * pending task, and only waits when nothing is runnable. This keeps every
 * core busy and can't deadlock however deep `spawn` recursion goes.
 *
 * Backpressure: when too many tasks are pending, `spawn` runs the new
 * subroutine itself (still isolated, with its own memory) instead of queueing.
 * ------------------------------------------------------------------------- */

enum { PENDING = 0, RUNNING = 1, DONE = 2 };
enum { MAX_PENDING = 4096 };

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t changed = PTHREAD_COND_INITIALIZER;
static rt_task *head;
static int pending;
static pthread_once_t workers_once = PTHREAD_ONCE_INIT;

static void unlink_task(rt_task *t) {
    if (t->prev) t->prev->next = t->next;
    else head = t->next;
    if (t->next) t->next->prev = t->prev;
    t->prev = t->next = NULL;
    pending--;
}

static void run_task(rt_task *t) {
    rt_arena *saved_arena = cur_arena;
    jmp_buf *saved_jmp = cur_jmp;
    jmp_buf jb;
    cur_arena = &t->arena;
    cur_jmp = &jb;
    if (setjmp(jb) == 0) {
        t->run(t->args);
    } else {
        t->crashed = 1;
        t->crash_kind = crash_kind;
        t->crash_line = crash_line;
    }
    cur_arena = saved_arena;
    cur_jmp = saved_jmp;

    pthread_mutex_lock(&lock);
    t->state = DONE;
    t->group->remaining--;
    pthread_cond_broadcast(&changed);
    pthread_mutex_unlock(&lock);
}

static void *worker(void *unused) {
    (void)unused;
    pthread_mutex_lock(&lock);
    for (;;) {
        while (!head) pthread_cond_wait(&changed, &lock);
        rt_task *t = head;
        unlink_task(t);
        t->state = RUNNING;
        pthread_mutex_unlock(&lock);
        run_task(t);
        pthread_mutex_lock(&lock);
    }
    return NULL;
}

static void start_workers(void) {
    long cores = sysconf(_SC_NPROCESSORS_ONLN);
    const char *env = getenv("ROUTINE_THREADS");
    if (env && atoi(env) > 0) cores = atoi(env);
    for (long i = 1; i < cores; i++) {
        pthread_t th;
        pthread_attr_t attr;
        pthread_attr_init(&attr);
        pthread_attr_setstacksize(&attr, 8u << 20);
        pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
        pthread_create(&th, &attr, worker, NULL);
        pthread_attr_destroy(&attr);
    }
}

void rt_group_init(rt_group *g, rt_task *tasks, int n) {
    memset(tasks, 0, sizeof(rt_task) * (size_t)n);
    g->tasks = tasks;
    g->n = n;
    g->remaining = n;
}

void rt_spawn(rt_group *g, int i, void (*run)(void *), void *args) {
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
    pthread_cond_broadcast(&changed);
    pthread_mutex_unlock(&lock);
}

void rt_wait(rt_group *g) {
    pthread_mutex_lock(&lock);
    for (;;) {
        if (g->remaining == 0) break;
        rt_task *t = NULL;
        for (int i = 0; i < g->n; i++) {
            if (g->tasks[i].state == PENDING) {
                t = &g->tasks[i];
                break;
            }
        }
        if (!t) t = head;
        if (!t) {
            pthread_cond_wait(&changed, &lock);
            continue;
        }
        unlink_task(t);
        t->state = RUNNING;
        pthread_mutex_unlock(&lock);
        run_task(t);
        pthread_mutex_lock(&lock);
    }
    pthread_mutex_unlock(&lock);
}

void rt_group_free(rt_group *g) {
    for (int i = 0; i < g->n; i++) arena_free(&g->tasks[i].arena);
}

/* ---------------------------------------------------------------------------
 * Start-up, I/O, strings, errors
 * ------------------------------------------------------------------------- */

void rt_init(int argc, char **argv) {
    (void)argc;
    (void)argv;
    cur_arena = &root_arena;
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
