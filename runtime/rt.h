/* Routine runtime: linked into every compiled program. */
#ifndef ROUTINE_RT_H
#define ROUTINE_RT_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct {
    const char *ptr;
    int64_t len;
} rt_str;

#define RT_STR(lit, n) ((rt_str){(lit), (n)})

/* The `error` type. */
typedef struct {
    rt_str msg;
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
typedef struct {
    rt_chunk *chunks;
    char *ptr;
    int64_t left;
    int64_t next_size;
} rt_arena;

/* One subroutine in a `spawn` block. Lives on the spawning routine's stack. */
typedef struct rt_group rt_group;
typedef struct rt_task {
    void (*run)(void *args);
    void *args;
    rt_group *group;
    struct rt_task *prev, *next;
    int state;
    int crashed;
    const char *crash_kind;
    int crash_line;
    rt_arena arena;
} rt_task;

struct rt_group {
    rt_task *tasks;
    int n;
    int remaining;
};

void rt_group_init(rt_group *g, rt_task *tasks, int n);
/* Start task i of the group. */
void rt_spawn(rt_group *g, int i, void (*run)(void *), void *args);
/* Wait for every task (the closing brace of `spawn`). Helps run tasks meanwhile. */
void rt_wait(rt_group *g);
/* Free the memory of every task in the group. */
void rt_group_free(rt_group *g);
/* The error value a `catch` sees for a crashed subroutine. */
rt_error rt_crash_error(const char *kind, int line);

rt_str rt_str_copy(rt_str s);
static inline rt_error rt_error_copy(rt_error e) {
    return (rt_error){rt_str_copy(e.msg)};
}
static inline rt_fn rt_fn_copy(rt_fn f) {
    if (f.copy) f.env = f.copy(f.env);
    return f;
}

/* Crashes print `crash: <kind> (line N)` to stderr and exit with code 101. */
_Noreturn void rt_crash(const char *kind, int line);

void rt_init(int argc, char **argv);
void *rt_alloc(int64_t size);

void rt_io_out(rt_str s);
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

static inline int64_t rt_index(int64_t i, int64_t len, int line) {
    if (i < 0 || i >= len) rt_crash("index out of bounds", line);
    return i;
}

#define RT_FAIL(f, code) \
    do {                 \
        if (!*(f)) *(f) = (code); \
    } while (0)

/* Integer arithmetic in three modes (decision 8):
 *   rt_op_T   crash on overflow (default)
 *   rt_cop_T  inside checked(...): record the failure in *f
 *   rt_wop_T  inside wrap(...): wrap around */
#define RT_INT_OPS(T, N, MIN, SIGNED)                                                   \
    static inline T rt_add_##N(T a, T b, int line) {                                    \
        T r;                                                                            \
        if (__builtin_add_overflow(a, b, &r)) rt_crash("overflow", line);               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_sub_##N(T a, T b, int line) {                                    \
        T r;                                                                            \
        if (__builtin_sub_overflow(a, b, &r)) rt_crash("overflow", line);               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_mul_##N(T a, T b, int line) {                                    \
        T r;                                                                            \
        if (__builtin_mul_overflow(a, b, &r)) rt_crash("overflow", line);               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_neg_##N(T a, int line) {                                         \
        T r;                                                                            \
        if (__builtin_sub_overflow((T)0, a, &r)) rt_crash("overflow", line);            \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_div_##N(T a, T b, int line) {                                    \
        if (b == 0) rt_crash("division by zero", line);                                 \
        if (SIGNED && a == (T)(MIN) && b == (T)-1) rt_crash("overflow", line);          \
        return (T)(a / b);                                                              \
    }                                                                                   \
    static inline T rt_mod_##N(T a, T b, int line) {                                    \
        if (b == 0) rt_crash("division by zero", line);                                 \
        if (SIGNED && b == (T)-1) return 0;                                             \
        return (T)(a % b);                                                              \
    }                                                                                   \
    static inline T rt_pow_##N(T a, T b, int line) {                                    \
        if (SIGNED && b < (T)0) rt_crash("negative exponent", line);                    \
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
        if (SIGNED && b < (T)0) {                                                       \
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
    static inline T rt_wadd_##N(T a, T b, int line) {                                   \
        (void)line;                                                                     \
        T r;                                                                            \
        __builtin_add_overflow(a, b, &r);                                               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_wsub_##N(T a, T b, int line) {                                   \
        (void)line;                                                                     \
        T r;                                                                            \
        __builtin_sub_overflow(a, b, &r);                                               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_wmul_##N(T a, T b, int line) {                                   \
        (void)line;                                                                     \
        T r;                                                                            \
        __builtin_mul_overflow(a, b, &r);                                               \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_wneg_##N(T a, int line) {                                        \
        (void)line;                                                                     \
        T r;                                                                            \
        __builtin_sub_overflow((T)0, a, &r);                                            \
        return r;                                                                       \
    }                                                                                   \
    static inline T rt_wdiv_##N(T a, T b, int line) {                                   \
        if (b == 0) rt_crash("division by zero", line);                                 \
        if (SIGNED && a == (T)(MIN) && b == (T)-1) return a;                            \
        return (T)(a / b);                                                              \
    }                                                                                   \
    static inline T rt_wmod_##N(T a, T b, int line) {                                   \
        if (b == 0) rt_crash("division by zero", line);                                 \
        if (SIGNED && b == (T)-1) return 0;                                             \
        return (T)(a % b);                                                              \
    }                                                                                   \
    static inline T rt_wpow_##N(T a, T b, int line) {                                   \
        if (SIGNED && b < (T)0) rt_crash("negative exponent", line);                    \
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

#endif
