#include "rt.h"

#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

_Noreturn void rt_crash(const char *kind, int line) {
    fflush(stdout);
    fprintf(stderr, "crash: %s (line %d)\n", kind, line);
    exit(101);
}

void rt_init(int argc, char **argv) {
    (void)argc;
    (void)argv;
}

/* Milestone 1: one bump arena for the whole program, never freed.
 * Milestone 3 replaces this with one arena per routine (decision 5). */
static char *arena_ptr;
static int64_t arena_left;

void *rt_alloc(int64_t size) {
    size = (size + 15) & ~(int64_t)15;
    if (size > arena_left) {
        int64_t chunk = size > (1 << 20) ? size : (1 << 20);
        arena_ptr = malloc((size_t)chunk);
        if (!arena_ptr) rt_crash("out of memory", 0);
        arena_left = chunk;
    }
    void *p = arena_ptr;
    arena_ptr += size;
    arena_left -= size;
    return p;
}

void rt_io_out(rt_str s) {
    fwrite(s.ptr, 1, (size_t)s.len, stdout);
    fputc('\n', stdout);
}

void rt_io_err(rt_str s) {
    fflush(stdout);
    fwrite(s.ptr, 1, (size_t)s.len, stderr);
    fputc('\n', stderr);
}

static rt_str copy_out(const char *buf, int n) {
    char *p = rt_alloc(n);
    memcpy(p, buf, (size_t)n);
    return (rt_str){p, n};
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
