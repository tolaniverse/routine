/* ---------------------------------------------------------------------------
 * Scheduler (design/subroutines.md)
 *
 * Every worker thread runs routines on one big stack of its own, the run
 * stack. Subroutines run on it like calls. One that has to wait parks: the
 * part of the run stack in use, from its stack pointer to the top, is copied
 * aside, and the thread goes on with other work. When it is woken, the bytes
 * are copied back to the same addresses and it goes on, so it always goes on
 * on the thread where it parked. Routines that never wait never get a copy.
 *
 * What runs on a run stack at once is a chain: a subroutine and the children
 * it runs inline at its `}`. A chain parks and resumes as a whole.
 *
 * Waking and parking race; a cont's state settles it:
 *   ARMED   the routine is about to park (it registered with someone)
 *   WOKEN   it was woken before it finished parking: don't sleep
 *   PARKED  its stack is saved; a waker queues it
 *   QUEUED  on its thread's ready list
 *   RUNNING
 * Every wait checks its condition again after waking, so extra wakes (late
 * timers, a cont that was reused) do no harm. Conts are never freed.
 * ------------------------------------------------------------------------- */

#include <sys/mman.h>
#ifdef __APPLE__
#include <sys/event.h>
#else
#include <sys/epoll.h>
#endif

/* ---- switching stacks ----
 * rt_ctx_switch(from, to): save the callee-saved registers on this stack, store
 * the stack pointer in *from, load `to`, restore that stack's registers, return
 * there. A new stack starts in rt_ctx_start, which calls chain_entry(). */
void rt_ctx_switch(void **from, void *to);
void rt_ctx_start(void);

#if defined(__APPLE__)
#define RT_SYM(s) "_" #s
#else
#define RT_SYM(s) #s
#endif

#if defined(__aarch64__)
__asm__(".text\n.p2align 4\n.globl " RT_SYM(rt_ctx_switch) "\n" RT_SYM(rt_ctx_switch) ":\n"
        "    sub sp, sp, #160\n"
        "    stp x19, x20, [sp, #0]\n    stp x21, x22, [sp, #16]\n    stp x23, x24, [sp, #32]\n"
        "    stp x25, x26, [sp, #48]\n    stp x27, x28, [sp, #64]\n    stp x29, x30, [sp, #80]\n"
        "    stp d8, d9, [sp, #96]\n    stp d10, d11, [sp, #112]\n    stp d12, d13, [sp, #128]\n    stp d14, d15, [sp, #144]\n"
        "    mov x9, sp\n    str x9, [x0]\n    mov sp, x1\n"
        "    ldp x19, x20, [sp, #0]\n    ldp x21, x22, [sp, #16]\n    ldp x23, x24, [sp, #32]\n"
        "    ldp x25, x26, [sp, #48]\n    ldp x27, x28, [sp, #64]\n    ldp x29, x30, [sp, #80]\n"
        "    ldp d8, d9, [sp, #96]\n    ldp d10, d11, [sp, #112]\n    ldp d12, d13, [sp, #128]\n    ldp d14, d15, [sp, #144]\n"
        "    add sp, sp, #160\n    ret\n"
        ".globl " RT_SYM(rt_ctx_start) "\n" RT_SYM(rt_ctx_start) ":\n"
        "    mov x29, #0\n    bl " RT_SYM(rt_chain_entry) "\n    brk #0\n");
enum { CTX_FRAME = 160, CTX_RET = 88 / 8 };
#elif defined(__x86_64__)
__asm__(".text\n.p2align 4\n.globl " RT_SYM(rt_ctx_switch) "\n" RT_SYM(rt_ctx_switch) ":\n"
        "    pushq %rbp\n    pushq %rbx\n    pushq %r12\n    pushq %r13\n    pushq %r14\n    pushq %r15\n"
        "    movq %rsp, (%rdi)\n    movq %rsi, %rsp\n"
        "    popq %r15\n    popq %r14\n    popq %r13\n    popq %r12\n    popq %rbx\n    popq %rbp\n    ret\n"
        ".globl " RT_SYM(rt_ctx_start) "\n" RT_SYM(rt_ctx_start) ":\n"
        "    xorl %ebp, %ebp\n    call " RT_SYM(rt_chain_entry) "\n    ud2\n");
enum { CTX_FRAME = 56, CTX_RET = 6 };
#else
#error "Routine's runtime switches stacks on arm64 and x86-64 only"
#endif

/* ---- sanitizers ----
 * Under AddressSanitizer and ThreadSanitizer, stack switches are announced,
 * and stack copies are made without the sanitizers looking (the stack holds
 * their redzones). Nothing here is compiled otherwise. */
#if defined(__has_feature)
#if __has_feature(address_sanitizer)
#define RT_ASAN 1
#endif
#if __has_feature(thread_sanitizer)
#define RT_TSAN 1
#endif
#endif
#if defined(__SANITIZE_ADDRESS__) && !defined(RT_ASAN)
#define RT_ASAN 1
#endif
#if defined(__SANITIZE_THREAD__) && !defined(RT_TSAN)
#define RT_TSAN 1
#endif

#ifdef RT_ASAN
void __sanitizer_start_switch_fiber(void **fake_stack_save, const void *bottom, size_t size);
void __sanitizer_finish_switch_fiber(void *fake_stack_save, const void **bottom_old, size_t *size_old);
void __asan_unpoison_memory_region(void const volatile *addr, size_t size);
/* Fake stacks live outside the stack and can't follow it when it moves. */
const char *__asan_default_options(void);
const char *__asan_default_options(void) {
    return "detect_stack_use_after_return=0";
}
#endif
#ifdef RT_TSAN
void *__tsan_get_current_fiber(void);
void *__tsan_create_fiber(unsigned flags);
void __tsan_destroy_fiber(void *fiber);
void __tsan_switch_to_fiber(void *fiber, unsigned flags);
#endif

#if defined(RT_ASAN) || defined(RT_TSAN)
__attribute__((no_sanitize("address", "thread"))) static void stack_copy(char *to, const char *from, size_t n) {
    volatile char *t = to;
    const volatile char *f = from;
    for (size_t i = 0; i < n; i++) t[i] = f[i];
}
#else
#define stack_copy memcpy
#endif

/* ---- conts and workers ---- */

enum { C_RUNNING, C_ARMED, C_WOKEN, C_PARKED, C_QUEUED, C_FREE };

typedef struct worker worker;
typedef struct rt_cont {
    atomic_int state;
    worker *home;
    char *sp;      /* where the chain's frames start on the home run stack */
    char *saved;   /* the frames, while parked */
    size_t size, cap;
    struct rt_cont *next; /* ready list or free list */
    int yielding;  /* parked only to let others run: go to the back */
    void *fiber;   /* ThreadSanitizer's name for the chain */
    struct rt_cont *fd_next; /* others waiting on the same socket (poll_lock) */
} rt_cont;

struct worker {
    char *lo, *top; /* run stack, with a guard page below lo */
    void *sched_sp; /* the scheduler's own stack, while a chain runs */
    pthread_cond_t cond;         /* sleeping: with `lock` */
    pthread_mutex_t rlock;       /* guards ready, ready_tail */
    rt_cont *ready, *ready_tail;
    atomic_int nready;           /* how many are on it, for a look without the lock */
    atomic_int asleep;
    /* Subroutines started here and not yet taken: the owner takes from the
     * bottom (newest first, depth first), others steal from the top. */
    pthread_mutex_t qlock;
    rt_task **q;
    int64_t qtop, qbottom, qcap;
    atomic_long qn;              /* how many, for a look without the lock */
    /* Tasks running on this worker, for the live tree (`kill -USR1`). */
    pthread_mutex_t reglock;
    rt_task *reg;
    unsigned seed;               /* where to start looking for work to steal */
    rt_cont *cur;     /* the running chain's cont, once it has parked */
    rt_cont *parking; /* set just before a chain switches away to park */
    int64_t slice;    /* when the running chain started or resumed */
    rt_task *start;   /* the task a new chain starts with */
    void *fiber, *sched_fiber; /* ThreadSanitizer: the running chain, the scheduler */
    const void *sched_lo;      /* AddressSanitizer: the scheduler's stack */
    size_t sched_size;
    char *dirty;               /* AddressSanitizer: frames left from here up */
    worker *next_idle;
};

static _Thread_local worker *cur_worker;
static worker *idle_workers; /* asleep with nothing to do; guarded by `lock` */
static worker *all_workers[MAX_THREADS]; /* every worker, for stealing and the tree */
static atomic_int n_workers;
static atomic_long n_pending;  /* tasks in all queues */
static atomic_int n_idle;      /* workers asleep */
static rt_cont *free_conts;  /* guarded by cont_lock (cont_here runs with `lock` held too) */
static pthread_mutex_t cont_lock = PTHREAD_MUTEX_INITIALIZER;
static int (*main_fn)(void);
static int main_code;
static atomic_int main_done;
static size_t run_stack_size = 8u << 20;

static int64_t now_ns(void);
static void run_task(rt_task *t);
static void wake_idle(void);
static void stack_guard_run(worker *w);

static char *map_stack(size_t size) {
    long page = sysconf(_SC_PAGESIZE);
    size_t guard = (size_t)page * 4;
    char *p = mmap(NULL, size + guard, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (p == MAP_FAILED) return NULL;
    mprotect(p, guard, PROT_NONE);
    return p + guard;
}

static worker *new_worker(size_t size) {
    worker *w = calloc(1, sizeof *w);
    if (!w) return NULL;
    w->lo = map_stack(size);
    if (!w->lo) {
        free(w);
        return NULL;
    }
    w->top = (char *)(((uintptr_t)(w->lo + size)) & ~(uintptr_t)63);
    pthread_cond_init(&w->cond, NULL);
    pthread_mutex_init(&w->rlock, NULL);
    pthread_mutex_init(&w->qlock, NULL);
    pthread_mutex_init(&w->reglock, NULL);
    w->qcap = 256;
    w->q = malloc(sizeof *w->q * (size_t)w->qcap);
    if (!w->q) {
        free(w);
        return NULL;
    }
    w->seed = (unsigned)(uintptr_t)w;
    int i = atomic_fetch_add(&n_workers, 1);
    if (i < MAX_THREADS) all_workers[i] = w;
    return w;
}

/* ---- queues of subroutines not yet started ---- */

static void queue_push(worker *w, rt_task *t) {
    pthread_mutex_lock(&w->qlock);
    if (w->qbottom - w->qtop == w->qcap) {
        int64_t n = w->qbottom - w->qtop, cap = w->qcap * 2;
        rt_task **q = malloc(sizeof *q * (size_t)cap);
        if (!q) {
            pthread_mutex_unlock(&w->qlock);
            rt_crash("out of memory", RT_NOWHERE);
        }
        for (int64_t i = 0; i < n; i++) q[i] = w->q[(w->qtop + i) % w->qcap];
        free(w->q);
        w->q = q;
        w->qcap = cap;
        w->qtop = 0;
        w->qbottom = n;
    }
    w->q[w->qbottom % w->qcap] = t;
    w->qbottom++;
    atomic_fetch_add(&w->qn, 1);
    pthread_mutex_unlock(&w->qlock);
}

/* Claim a task: whoever flips it from pending first runs it. Entries of
 * tasks a waiting parent already ran itself are skipped. */
static int claim(rt_task *t) {
    int s = PENDING;
    if (!atomic_compare_exchange_strong(&t->state, &s, RUNNING)) return 0;
    atomic_fetch_sub(&n_pending, 1);
    atomic_fetch_add_explicit(&dequeued, 1, memory_order_relaxed);
    return 1;
}

static rt_task *queue_take(worker *w, int steal) {
    if (atomic_load_explicit(&w->qn, memory_order_relaxed) == 0) return NULL;
    pthread_mutex_lock(&w->qlock);
    rt_task *got = NULL;
    while (w->qbottom > w->qtop) {
        rt_task *t;
        if (steal) t = w->q[w->qtop++ % w->qcap];
        else t = w->q[--w->qbottom % w->qcap];
        atomic_fetch_sub(&w->qn, 1);
        if (claim(t)) {
            got = t;
            break;
        }
    }
    pthread_mutex_unlock(&w->qlock);
    return got;
}

/* A parent at its closing brace runs a child of its own that nobody took
 * yet. Its children were queued on this worker (a chain stays on its worker),
 * and its entry leaves the queue under the queue's lock, since the group is
 * freed after the brace: no entry may point into it then. */
static rt_task *take_own(worker *w, rt_group *g) {
    rt_task *got = NULL;
    pthread_mutex_lock(&w->qlock);
    for (int64_t i = w->qbottom - 1; i >= w->qtop && !got; i--) {
        rt_task *t = w->q[i % w->qcap];
        if (t->group != g || !claim(t)) continue;
        for (int64_t k = i; k + 1 < w->qbottom; k++) w->q[k % w->qcap] = w->q[(k + 1) % w->qcap];
        w->qbottom--;
        atomic_fetch_sub(&w->qn, 1);
        got = t;
    }
    pthread_mutex_unlock(&w->qlock);
    return got;
}

/* Work for `w`: its own newest, else the oldest of someone else's. */
static rt_task *find_task(worker *w) {
    rt_task *t = queue_take(w, 0);
    if (t || atomic_load(&n_pending) == 0) return t;
    int n = atomic_load(&n_workers);
    if (n > MAX_THREADS) n = MAX_THREADS;
    w->seed = w->seed * 1103515245u + 12345u;
    int from = (int)(w->seed >> 8) % n;
    for (int k = 0; k < n; k++) {
        worker *v = all_workers[(from + k) % n];
        if (v && v != w && (t = queue_take(v, 1))) return t;
    }
    return NULL;
}

/* Call with `lock` held. Wakes a sleeping worker, and takes it off the idle
 * list at once, so nobody counts on it for other work: its signals could merge
 * and it would do only one of them. */
static void wake_worker(worker *w) {
    worker **p = &idle_workers;
    while (*p && *p != w) p = &(*p)->next_idle;
    if (*p) *p = w->next_idle;
    if (atomic_exchange(&w->asleep, 0)) atomic_fetch_sub(&n_idle, 1);
    pthread_cond_signal(&w->cond);
}

static void push_ready(worker *w, rt_cont *c, int back) {
    c->next = NULL;
    pthread_mutex_lock(&w->rlock);
    if (back || !w->ready) {
        if (w->ready_tail) w->ready_tail->next = c;
        else w->ready = c;
        w->ready_tail = c;
    } else {
        c->next = w->ready;
        w->ready = c;
    }
    atomic_fetch_add(&w->nready, 1);
    pthread_mutex_unlock(&w->rlock);
    if (atomic_load(&w->asleep)) {
        pthread_mutex_lock(&lock);
        if (atomic_load(&w->asleep)) wake_worker(w);
        pthread_mutex_unlock(&lock);
    }
}

static rt_cont *pop_ready(worker *w) {
    if (atomic_load(&w->nready) == 0) return NULL;
    pthread_mutex_lock(&w->rlock);
    rt_cont *c = w->ready;
    if (c) {
        w->ready = c->next;
        if (!w->ready) w->ready_tail = NULL;
        atomic_fetch_sub(&w->nready, 1);
    }
    pthread_mutex_unlock(&w->rlock);
    return c;
}

/* No lock needed. */
static void wake_locked(rt_cont *c) {
    if (!c) return;
    for (;;) {
        int s = atomic_load(&c->state);
        if (s == C_ARMED) {
            if (atomic_compare_exchange_weak(&c->state, &s, C_WOKEN)) return;
        } else if (s == C_PARKED) {
            if (atomic_compare_exchange_weak(&c->state, &s, C_QUEUED)) {
                push_ready(c->home, c, 1);
                return;
            }
        } else {
            return; /* running, already woken or queued, or free */
        }
    }
}

static void rt_wake(rt_cont *c) {
    wake_locked(c);
}

/* The running chain's cont, made the first time it is needed. */
static rt_cont *cont_here(void) {
    worker *w = cur_worker;
    if (!w->cur) {
        pthread_mutex_lock(&cont_lock);
        rt_cont *c = free_conts;
        if (c) free_conts = c->next;
        pthread_mutex_unlock(&cont_lock);
        if (!c) c = calloc(1, sizeof *c);
        if (!c) rt_crash("out of memory", RT_NOWHERE);
        c->home = w;
        c->next = NULL;
        c->yielding = 0;
        atomic_store(&c->state, C_RUNNING);
        w->cur = c;
    }
    return w->cur;
}

/* Arm before registering anywhere, then check the condition, then park. */
static rt_cont *arm(void) {
    rt_cont *c = cont_here();
    atomic_store(&c->state, C_ARMED);
    if (cur_task) atomic_store(&cur_task->parked, c);
    atomic_thread_fence(memory_order_seq_cst); /* before the caller looks at its condition again */
    return c;
}

/* Stand down without parking (the condition held after all). */
static void disarm(rt_cont *c) {
    atomic_store(&c->state, C_RUNNING);
    if (cur_task) atomic_store(&cur_task->parked, NULL);
}

/* AddressSanitizer marks frames' redzones and clears them when a function
 * returns. Frames of a chain that parked or ended never return, so before the
 * run stack is used again, what they left is cleared. */
static void left_from(worker *w, char *sp) {
    (void)w, (void)sp;
#ifdef RT_ASAN
    if (!w->dirty || sp < w->dirty) w->dirty = sp;
#endif
}

static void clean_stack(worker *w) {
    (void)w;
#ifdef RT_ASAN
    if (w->dirty) __asan_unpoison_memory_region(w->dirty, (size_t)(w->top - w->dirty));
    w->dirty = NULL;
#endif
}

/* Around every switch between the scheduler and a chain. */
static void to_chain(worker *w, void **fake) {
    (void)w, (void)fake;
#ifdef RT_ASAN
    __sanitizer_start_switch_fiber(fake, w->lo, (size_t)(w->top - w->lo));
#endif
#ifdef RT_TSAN
    __tsan_switch_to_fiber(w->fiber, 0);
#endif
}

static void in_chain(worker *w, void *fake) {
    (void)w, (void)fake;
#ifdef RT_ASAN
    __sanitizer_finish_switch_fiber(fake, &w->sched_lo, &w->sched_size);
#endif
}

static void to_scheduler(worker *w, void **fake) {
    (void)w, (void)fake;
#ifdef RT_ASAN
    __sanitizer_start_switch_fiber(fake, w->sched_lo, w->sched_size);
#endif
#ifdef RT_TSAN
    __tsan_switch_to_fiber(w->sched_fiber, 0);
#endif
}

static void in_scheduler(void *fake) {
    (void)fake;
#ifdef RT_ASAN
    __sanitizer_finish_switch_fiber(fake, NULL, NULL);
#endif
}

static void sock_home_set(rt_arena *a);
static rt_arena *sock_home_get(void);

/* Give up the thread until woken. Per-routine state that lives in thread
 * locals goes with the stack. */
static void park(rt_cont *c) {
    /* Parents running children inline on this chain are about to leave with
     * it: their children elsewhere need their traces from now on. */
    for (inline_run *n = inline_top; n; n = n->next)
        if (!n->g->snap) snapshot(n->g);
    inline_run *inl = inline_top;
    sigjmp_buf *jmp = cur_jmp;
    rt_task *task = cur_task, *mem = cur_task_for_mem;
    rt_arena *arena = cur_arena, *home = sock_home_get();
    atomic_int *flag = rt_cancel_flag;
    worker *w = cur_worker;
    w->parking = c;
    c->fiber = w->fiber;
    void *fake = NULL;
    to_scheduler(w, &fake);
    rt_ctx_switch((void **)&c->sp, w->sched_sp);
    in_chain(cur_worker, fake);
    inline_top = inl;
    cur_jmp = jmp;
    cur_task = task;
    cur_task_for_mem = mem;
    cur_arena = arena;
    sock_home_set(home);
    rt_cancel_flag = flag;
    if (task) atomic_store(&task->parked, NULL);
}

/* Back on the scheduler's stack after a chain switched away. */
static void after_switch(worker *w) {
    rt_cont *c = w->parking;
    w->parking = NULL;
    if (!c) { /* the chain finished */
        rt_cont *done = w->cur;
        w->cur = NULL;
#ifdef RT_TSAN
        if (w->fiber) __tsan_destroy_fiber(w->fiber);
        w->fiber = NULL;
#endif
        if (done) {
            if (done->cap > (64u << 10)) {
                free(done->saved);
                done->saved = NULL;
                done->cap = 0;
            }
            atomic_store(&done->state, C_FREE);
            pthread_mutex_lock(&cont_lock);
            done->next = free_conts;
            free_conts = done;
            pthread_mutex_unlock(&cont_lock);
        }
        return;
    }
    w->cur = NULL;
    left_from(w, c->sp);
    size_t size = (size_t)(w->top - c->sp);
    if (size > c->cap) {
        size_t cap = size < 256 ? 256 : size + size / 2;
        char *p = realloc(c->saved, cap);
        if (!p) rt_crash("out of memory", RT_NOWHERE);
        c->saved = p;
        c->cap = cap;
    }
    stack_copy(c->saved, c->sp, size);
    c->size = size;
    int s = C_ARMED;
    if (!atomic_compare_exchange_strong(&c->state, &s, C_PARKED)) {
        /* Woken while parking, or yielding: run it again later. */
        atomic_store(&c->state, C_QUEUED);
        int back = c->yielding;
        c->yielding = 0;
        push_ready(w, c, back);
    }
}

static void resume(worker *w, rt_cont *c) {
    w->cur = c;
    w->fiber = c->fiber;
    clean_stack(w);
    stack_copy(c->sp, c->saved, c->size);
    atomic_store(&c->state, C_RUNNING);
    w->slice = now_ns();
    void *fake = NULL;
    to_chain(w, &fake);
    rt_ctx_switch(&w->sched_sp, c->sp);
    in_scheduler(fake);
    after_switch(w);
}

static void start_chain(worker *w, rt_task *t) {
    w->cur = NULL;
    w->start = t;
    w->slice = now_ns();
    clean_stack(w);
    void **sp = (void **)(void *)(w->top - CTX_FRAME);
    memset(sp, 0, CTX_FRAME);
    sp[CTX_RET] = (void *)rt_ctx_start;
#ifdef RT_TSAN
    w->fiber = __tsan_create_fiber(0);
#endif
    void *fake = NULL;
    to_chain(w, &fake);
    rt_ctx_switch(&w->sched_sp, sp);
    in_scheduler(fake);
    after_switch(w);
}

/* First function on a fresh run stack. Never returns. */
void rt_chain_entry(void) {
    worker *w = cur_worker;
    in_chain(w, NULL);
    /* Thread locals may still hold a chain that parked here. */
    inline_top = NULL;
    cur_jmp = NULL;
    cur_task = NULL;
    cur_task_for_mem = NULL;
    rt_cancel_flag = NULL;
    sock_home_set(NULL);
    if (w->start) {
        rt_task *t = w->start;
        w->start = NULL;
        run_task(t);
    } else {
        main_code = main_fn();
        fflush(stdout);
        atomic_store(&main_done, 1);
    }
    w = cur_worker;
    w->parking = NULL;
    left_from(w, (char *)__builtin_frame_address(0) - 4096); /* this frame and what it calls next */
    to_scheduler(w, NULL); /* this chain's stack is done with: no fake stack to keep */
    void *unused;
    rt_ctx_switch(&unused, w->sched_sp);
    abort();
}

/* The scheduler loop of one thread: resume its own parked chains first, then
 * start new subroutines, else sleep. */
static void schedule(worker *w) {
    for (;;) {
        if (w == main_worker && atomic_load(&main_done)) break;
        rt_cont *c = pop_ready(w);
        if (c) {
            resume(w, c);
            continue;
        }
        rt_task *t = find_task(w);
        if (t) {
            if (atomic_load(&n_pending) > 0) wake_idle(); /* more for others */
            start_chain(w, t);
            continue;
        }
        /* Nothing to do: sleep, after one more look, since work that arrives
         * while we go to sleep sees `asleep` and wakes us. */
        pthread_mutex_lock(&lock);
        atomic_store(&w->asleep, 1);
        atomic_fetch_add(&n_idle, 1);
        w->next_idle = idle_workers;
        idle_workers = w;
        if (atomic_load(&w->nready) > 0 || atomic_load(&n_pending) > 0 || (w == main_worker && atomic_load(&main_done))) {
            wake_worker(w);
        }
        while (atomic_load(&w->asleep)) pthread_cond_wait(&w->cond, &lock);
        pthread_mutex_unlock(&lock);
    }
}

/* There is new work anyone can do: wake one sleeping worker, if any. */
static void wake_idle(void) {
    if (atomic_load(&n_idle) == 0) return;
    pthread_mutex_lock(&lock);
    if (idle_workers) wake_worker(idle_workers);
    pthread_mutex_unlock(&lock);
}

/* ---- loops give up the thread now and then ---- */

void rt_loop_tick(void) {
    rt_check_cancel();
    worker *w = cur_worker;
    if (!w || atomic_load_explicit(&w->nready, memory_order_relaxed) == 0) return;
    if (now_ns() - w->slice < 10 * 1000000LL) return;
    rt_cont *c = cont_here();
    c->yielding = 1;
    atomic_store(&c->state, C_WOKEN); /* parks, and goes straight to the back */
    park(c);
}

/* ---- timers ---- */

typedef struct {
    int64_t at;
    rt_cont *c;
} timer;

static pthread_mutex_t timer_lock = PTHREAD_MUTEX_INITIALIZER;
static timer *timers;
static int timer_n, timer_cap;
static int poll_fd = -1, poll_pipe[2] = {-1, -1};
static pthread_once_t poller_once = PTHREAD_ONCE_INIT;
static void start_poller(void);

static void poller_nudge(void) {
    char b = 1;
    ssize_t r = write(poll_pipe[1], &b, 1);
    (void)r;
}

static void timer_add(int64_t at, rt_cont *c) {
    pthread_once(&poller_once, start_poller);
    pthread_mutex_lock(&timer_lock);
    if (timer_n == timer_cap) {
        int cap = timer_cap ? timer_cap * 2 : 64;
        timer *t = realloc(timers, sizeof *t * (size_t)cap);
        if (!t) {
            pthread_mutex_unlock(&timer_lock);
            rt_crash("out of memory", RT_NOWHERE);
        }
        timers = t;
        timer_cap = cap;
    }
    int i = timer_n++;
    while (i > 0 && timers[(i - 1) / 2].at > at) {
        timers[i] = timers[(i - 1) / 2];
        i = (i - 1) / 2;
    }
    timers[i] = (timer){at, c};
    int first = i == 0;
    pthread_mutex_unlock(&timer_lock);
    if (first) poller_nudge();
}

/* Wakes what is due; returns ms until the next timer, or -1. */
static int timers_fire(void) {
    int64_t now = now_ns();
    for (;;) {
        pthread_mutex_lock(&timer_lock);
        if (timer_n == 0) {
            pthread_mutex_unlock(&timer_lock);
            return -1;
        }
        if (timers[0].at > now) {
            int64_t ms = (timers[0].at - now) / 1000000 + 1;
            pthread_mutex_unlock(&timer_lock);
            return ms > 1000000 ? 1000000 : (int)ms;
        }
        rt_cont *c = timers[0].c;
        timer last = timers[--timer_n];
        int i = 0;
        for (;;) {
            int k = 2 * i + 1;
            if (k >= timer_n) break;
            if (k + 1 < timer_n && timers[k + 1].at < timers[k].at) k++;
            if (timers[k].at >= last.at) break;
            timers[i] = timers[k];
            i = k;
        }
        if (timer_n > 0) timers[i] = last;
        pthread_mutex_unlock(&timer_lock);
        rt_wake(c);
    }
}

/* Sleep until `at` (now_ns) or a wake; returns 1 if the routine was stopped. */
static int sleep_until(int64_t at) {
    for (;;) {
        if (rt_is_cancelled()) return 1;
        if (now_ns() >= at) return 0;
        rt_cont *c = arm();
        timer_add(at, c);
        if (rt_is_cancelled() || now_ns() >= at) {
            disarm(c);
            continue;
        }
        park(c);
    }
}

/* ---- the poller: sockets and timers ---- */

/* Who waits on each descriptor, to read and to write: lists through fd_next.
 *
 * Sockets (waits that pass their `closed` flag) are registered once, edge
 * triggered: the system reports each change, and the poller either wakes the
 * waiters or, with none, notes it in rready/wready for the next one. So a
 * wait costs no system call. `owner` is that flag: a new socket on a reused
 * descriptor number is registered again.
 *
 * Other waits (a connect in progress, ping, stdin) ask once at a time. */
enum { FD_NONE, FD_ONCE, FD_EDGE };
typedef struct {
    rt_cont *r, *w;
    void *owner;
    unsigned char mode, rready, wready;
} fd_wait;

static rt_cont *fd_pop(rt_cont **list) {
    rt_cont *c = *list;
    if (c) *list = c->fd_next;
    return c;
}

/* Takes `c` off the list; 0 if it wasn't on it (the poller took it). */
static int fd_drop(rt_cont **list, rt_cont *c) {
    while (*list && *list != c) list = &(*list)->fd_next;
    if (!*list) return 0;
    *list = c->fd_next;
    return 1;
}

static pthread_mutex_t poll_lock = PTHREAD_MUTEX_INITIALIZER;
static fd_wait *fd_waits;
static int fd_cap;

static void *poller(void *unused);

static void start_poller(void) {
    if (pipe(poll_pipe) != 0) abort();
    fcntl(poll_pipe[0], F_SETFL, O_NONBLOCK);
    fcntl(poll_pipe[0], F_SETFD, FD_CLOEXEC);
    fcntl(poll_pipe[1], F_SETFD, FD_CLOEXEC);
#ifdef __APPLE__
    poll_fd = kqueue();
    struct kevent ev;
    EV_SET(&ev, poll_pipe[0], EVFILT_READ, EV_ADD, 0, 0, NULL);
    kevent(poll_fd, &ev, 1, NULL, 0, NULL);
#else
    poll_fd = epoll_create1(EPOLL_CLOEXEC);
    struct epoll_event ev = {.events = EPOLLIN, .data.fd = poll_pipe[0]};
    epoll_ctl(poll_fd, EPOLL_CTL_ADD, poll_pipe[0], &ev);
#endif
    if (poll_fd < 0) abort();
    pthread_t th;
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    pthread_create(&th, &attr, poller, NULL);
    pthread_attr_destroy(&attr);
}

/* Call with poll_lock held: report every change of `fd` from now on. */
static void poll_edge(int fd) {
#ifdef __APPLE__
    struct kevent ev[2];
    EV_SET(&ev[0], fd, EVFILT_READ, EV_ADD | EV_CLEAR, 0, 0, NULL);
    EV_SET(&ev[1], fd, EVFILT_WRITE, EV_ADD | EV_CLEAR, 0, 0, NULL);
    kevent(poll_fd, ev, 2, NULL, 0, NULL);
#else
    struct epoll_event ev = {.events = EPOLLIN | EPOLLOUT | EPOLLRDHUP | EPOLLET, .data.fd = fd};
    if (epoll_ctl(poll_fd, EPOLL_CTL_ADD, fd, &ev) != 0 && errno == EEXIST) epoll_ctl(poll_fd, EPOLL_CTL_MOD, fd, &ev);
#endif
}

/* Call with poll_lock held. Ask the system to tell us about `fd` again. */
static void poll_arm(int fd) {
    fd_wait *f = &fd_waits[fd];
#ifdef __APPLE__
    struct kevent ev[2];
    int n = 0;
    if (f->r) EV_SET(&ev[n++], fd, EVFILT_READ, EV_ADD | EV_ONESHOT, 0, 0, NULL);
    if (f->w) EV_SET(&ev[n++], fd, EVFILT_WRITE, EV_ADD | EV_ONESHOT, 0, 0, NULL);
    if (n) kevent(poll_fd, ev, n, NULL, 0, NULL);
#else
    struct epoll_event ev = {.events = (f->r ? EPOLLIN | EPOLLRDHUP : 0) | (f->w ? EPOLLOUT : 0) | EPOLLONESHOT, .data.fd = fd};
    if (!f->r && !f->w) return;
    if (epoll_ctl(poll_fd, EPOLL_CTL_MOD, fd, &ev) != 0 && errno == ENOENT) epoll_ctl(poll_fd, EPOLL_CTL_ADD, fd, &ev);
#endif
}

/* `fd` is ready: wake its waiters. Edge-triggered sockets wake everyone
 * waiting in that direction (several may wait on one listener, and one edge
 * may stand for several connections), or note it for the next one. Others
 * wake one waiter, and ask again for the rest (their events are one-shot).
 * With `all`, wake everyone. */
static void fd_event(int fd, int readable, int writable, int all) {
    rt_cont *wake[64];
    int n = 0, more = 0, nr = 0, nw = 0;
    pthread_mutex_lock(&poll_lock);
    if (fd < fd_cap) {
        fd_wait *f = &fd_waits[fd];
        int every = all || f->mode == FD_EDGE;
        for (;;) {
            rt_cont *r = readable ? fd_pop(&f->r) : NULL, *w = writable ? fd_pop(&f->w) : NULL;
            if (r) wake[n++] = r, nr++;
            if (w) wake[n++] = w, nw++;
            if ((!r && !w) || !every) break;
            if (n >= 62) {
                more = 1;
                break;
            }
        }
        if (f->mode == FD_EDGE) {
            /* Nobody was waiting: the next one to wait goes on at once. */
            if (readable) f->rready = nr == 0;
            if (writable) f->wready = nw == 0;
        } else if (f->mode == FD_ONCE) {
            poll_arm(fd);
        }
    }
    pthread_mutex_unlock(&poll_lock);
    for (int i = 0; i < n; i++) rt_wake(wake[i]);
    if (more) fd_event(fd, readable, writable, all);
}

/* A descriptor is about to be closed: forget how it was registered. */
static void poller_forget(int fd) {
    if (fd < 0) return;
    pthread_mutex_lock(&poll_lock);
    if (fd < fd_cap) {
        fd_wait *f = &fd_waits[fd];
        f->mode = FD_NONE;
        f->owner = NULL;
        f->rready = f->wready = 0;
    }
    pthread_mutex_unlock(&poll_lock);
}

/* A socket was closed: wake whoever waits on it. */
static void poller_closed(int fd) {
    if (fd >= 0) fd_event(fd, 1, 1, 1);
}

static void *poller(void *unused) {
    (void)unused;
    for (;;) {
        int ms = timers_fire();
#ifdef __APPLE__
        struct kevent evs[256];
        struct timespec ts = {ms / 1000, (long)(ms % 1000) * 1000000};
        int n = kevent(poll_fd, NULL, 0, evs, 256, ms < 0 ? NULL : &ts);
        for (int i = 0; i < n; i++) {
            int fd = (int)evs[i].ident;
            if (fd == poll_pipe[0]) {
                char buf[256];
                while (read(fd, buf, sizeof buf) > 0) {}
                continue;
            }
            fd_event(fd, evs[i].filter == EVFILT_READ, evs[i].filter == EVFILT_WRITE, 0);
        }
#else
        struct epoll_event evs[256];
        int n = epoll_wait(poll_fd, evs, 256, ms);
        for (int i = 0; i < n; i++) {
            int fd = evs[i].data.fd;
            if (fd == poll_pipe[0]) {
                char buf[256];
                while (read(fd, buf, sizeof buf) > 0) {}
                continue;
            }
            uint32_t e = evs[i].events, bad = EPOLLERR | EPOLLHUP;
            fd_event(fd, (e & (EPOLLIN | EPOLLRDHUP | bad)) != 0, (e & (EPOLLOUT | bad)) != 0, 0);
        }
#endif
    }
    return NULL;
}

/* Call with poll_lock held. */
static fd_wait *fd_slot(int fd) {
    if (fd >= fd_cap) {
        int cap = fd_cap ? fd_cap : 256;
        while (cap <= fd) cap *= 2;
        fd_wait *n = realloc(fd_waits, sizeof *n * (size_t)cap);
        if (!n) {
            pthread_mutex_unlock(&poll_lock);
            rt_crash("out of memory", RT_NOWHERE);
        }
        memset(n + fd_cap, 0, sizeof *n * (size_t)(cap - fd_cap));
        fd_waits = n;
        fd_cap = cap;
    }
    return &fd_waits[fd];
}

/* Wait until `fd` is ready for `events` (POLLIN or POLLOUT), it is closed, the
 * deadline passes (now_ns; -1 for none) or the routine is stopped. Ready may
 * be a false alarm: callers try again, and wait again if they must. */
static int park_fd(int fd, atomic_int *closed, short events, int64_t deadline) {
    pthread_once(&poller_once, start_poller);
    int reading = (events & POLLIN) != 0;
    for (;;) {
        if (rt_is_cancelled()) return WAIT_CANCELLED;
        if (closed && atomic_load(closed)) return WAIT_CLOSED;
        if (deadline >= 0 && now_ns() >= deadline) return WAIT_TIMEOUT;
        struct pollfd p = {fd, events, 0};
        if (!closed && poll(&p, 1, 0) > 0) return WAIT_READY;
        rt_cont *c = arm();
        pthread_mutex_lock(&poll_lock);
        fd_wait *f = fd_slot(fd);
        rt_cont **list = reading ? &f->r : &f->w;
        if (closed) {
            if (f->mode != FD_EDGE || f->owner != (void *)closed) {
                /* A new socket, perhaps on a number used before. */
                f->mode = FD_EDGE;
                f->owner = closed;
                f->rready = f->wready = 0;
                poll_edge(fd);
            }
            unsigned char *ready = reading ? &f->rready : &f->wready;
            if (*ready) {
                *ready = 0;
                pthread_mutex_unlock(&poll_lock);
                disarm(c);
                return WAIT_READY;
            }
        } else {
            f->mode = FD_ONCE;
            f->owner = NULL;
        }
        fd_drop(list, c);
        c->fd_next = *list;
        *list = c;
        if (!closed) poll_arm(fd);
        pthread_mutex_unlock(&poll_lock);
        if (deadline >= 0) timer_add(deadline, c);
        /* Look again now that we are registered: what happened in between counts. */
        if (rt_is_cancelled() || (closed && atomic_load(closed)) || (!closed && poll(&p, 1, 0) > 0)) disarm(c);
        else park(c);
        pthread_mutex_lock(&poll_lock);
        int still = fd_drop(&fd_waits[fd].r, c) | fd_drop(&fd_waits[fd].w, c);
        pthread_mutex_unlock(&poll_lock);
        if (!still && closed) return atomic_load(closed) ? WAIT_CLOSED : WAIT_READY; /* the poller woke us */
    }
}

/* ---- helper threads for calls that block inside the system ----
 * The routine parks while a helper makes the call. `fn` and `arg` must not
 * point into the routine's stack: it is reused while the routine is parked. */

typedef struct job {
    void (*fn)(void *);
    void *arg;
    rt_cont *c;
    atomic_int done;
    struct job *next;
} job;

static pthread_mutex_t job_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t job_cond = PTHREAD_COND_INITIALIZER;
static job *jobs, *jobs_tail;
static int helpers, helpers_idle;

static void *helper(void *unused) {
    (void)unused;
    pthread_mutex_lock(&job_lock);
    for (;;) {
        while (!jobs) {
            helpers_idle++;
            pthread_cond_wait(&job_cond, &job_lock);
            helpers_idle--;
        }
        job *j = jobs;
        jobs = j->next;
        if (!jobs) jobs_tail = NULL;
        pthread_mutex_unlock(&job_lock);
        j->fn(j->arg);
        rt_cont *c = j->c;
        atomic_store(&j->done, 1);
        rt_wake(c);
        pthread_mutex_lock(&job_lock);
    }
    return NULL;
}

/* Run fn(arg) on a helper thread and wait for it. Can't be stopped half-way. */
static void rt_blocking(void (*fn)(void *), void *arg) {
    if (!cur_worker) {
        fn(arg);
        return;
    }
    job *j = calloc(1, sizeof *j);
    if (!j) rt_crash("out of memory", RT_NOWHERE);
    j->fn = fn;
    j->arg = arg;
    rt_cont *c = arm();
    j->c = c;
    pthread_mutex_lock(&job_lock);
    if (jobs_tail) jobs_tail->next = j;
    else jobs = j;
    jobs_tail = j;
    if (helpers_idle == 0 && helpers < 64) {
        pthread_t th;
        pthread_attr_t attr;
        pthread_attr_init(&attr);
        pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
        if (pthread_create(&th, &attr, helper, NULL) == 0) helpers++;
        pthread_attr_destroy(&attr);
    }
    pthread_cond_signal(&job_cond);
    pthread_mutex_unlock(&job_lock);
    for (;;) {
        if (atomic_load(&j->done)) {
            disarm(c);
            break;
        }
        park(c);
        if (atomic_load(&j->done)) break;
        c = arm();
        j->c = c; /* the same cont; re-armed for the next wait */
    }
    free(j);
}

/* ---- threads ---- */

static void *worker_thread(void *arg) {
    worker *w = arg;
    cur_worker = w;
#ifdef RT_TSAN
    w->sched_fiber = __tsan_get_current_fiber();
#endif
    stack_guard_run(w);
    schedule(w);
    return NULL;
}

/* Call with `lock` held, or before other threads run. */
static void start_worker(void) {
    worker *w = new_worker(run_stack_size);
    if (!w) return;
    pthread_t th;
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setstacksize(&attr, 1u << 20);
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    if (pthread_create(&th, &attr, worker_thread, w) == 0) threads++;
    pthread_attr_destroy(&attr);
}

/* Runs `main` as the first chain on this thread, with every other worker
 * started; returns its exit code once it is done. */
int rt_run_main(int (*fn)(void)) {
    struct rlimit rl;
    size_t size = 8u << 20;
    if (getrlimit(RLIMIT_STACK, &rl) == 0 && rl.rlim_cur != RLIM_INFINITY && rl.rlim_cur > size) size = (size_t)rl.rlim_cur;
    if (size > (1u << 30)) size = 1u << 30;
    main_worker = new_worker(size);
    if (!main_worker) {
        fprintf(stderr, "crash: out of memory\n");
        return 101;
    }
    cur_worker = main_worker;
#ifdef RT_TSAN
    main_worker->sched_fiber = __tsan_get_current_fiber();
#endif
    stack_guard_run(main_worker);
    main_fn = fn;
    long n = sysconf(_SC_NPROCESSORS_ONLN);
    const char *env = getenv("ROUTINE_THREADS");
    if (env && atoi(env) > 0) n = atoi(env);
    if (n < 1) n = 1;
    pthread_mutex_lock(&lock);
    cores = (int)n;
    threads = 1;
    for (long i = 1; i < n; i++) start_worker();
    pthread_mutex_unlock(&lock);
    start_chain(main_worker, NULL);
    schedule(main_worker);
    return main_code;
}
