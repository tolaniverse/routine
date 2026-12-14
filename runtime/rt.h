/* Routine runtime: linked into every compiled program. */
#ifndef ROUTINE_RT_H
#define ROUTINE_RT_H

#include <stdbool.h>
#include <stdint.h>

typedef struct {
    const char *ptr;
    int64_t len;
} rt_str;

#define RT_STR(lit, n) ((rt_str){(lit), (n)})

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

/* Checked integer arithmetic (decision 8: overflow crashes). */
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
