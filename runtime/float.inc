/* f64: conversions, text, JSON. Included at the end of rt.c. */

_Noreturn void rt_f64_crash(int code, rt_at line) {
    rt_crash(rt_arith_error(code).msg.ptr, line);
}

__int128 rt_cf64_to_int(double a, __int128 lo, __int128 hi, int *f) {
    double t = trunc(a);
    if (t >= (double)lo && t < (double)hi + 1) return (__int128)t;
    RT_FAIL(f, 1);
    return 0;
}

__int128 rt_f64_to_int(double a, __int128 lo, __int128 hi, rt_at line) {
    int bad = 0;
    __int128 v = rt_cf64_to_int(a, lo, hi, &bad);
    if (bad) rt_crash("overflow", line);
    return v;
}

rt_str rt_str_from_f64(double v) {
    char sci[40], digits[20], buf[48];
    /* 15 digits always survive, so start there; the tiniest (subnormal) numbers
     * carry fewer. */
    int p = v != 0 && fabs(v) < 2.3e-308 ? 1 : 15;
    for (; p <= 17; p++) {
        snprintf(sci, sizeof sci, "%.*e", p - 1, v);
        if (strtod(sci, NULL) == v) break;
    }
    /* sci is [-]d.ddde[+-]xx */
    const char *s = sci;
    int neg = *s == '-', n = 0;
    for (s += neg; *s != 'e'; s++) {
        if (*s != '.') digits[n++] = *s;
    }
    int x = atoi(s + 1);
    while (n > 1 && digits[n - 1] == '0') n--;
    char *o = buf;
    if (neg) *o++ = '-';
    if (x < -5 || x >= 16) {
        *o++ = digits[0];
        if (n > 1) *o++ = '.';
        for (int i = 1; i < n; i++) *o++ = digits[i];
        o += snprintf(o, (size_t)(buf + sizeof buf - o), "e%d", x);
    } else {
        if (x < 0) *o++ = '0';
        for (int i = 0; i <= x; i++) *o++ = i < n ? digits[i] : '0';
        *o++ = '.';
        for (int i = x + 1; i < 0; i++) *o++ = '0';
        int from = x < 0 ? 0 : x + 1;
        if (from >= n) *o++ = '0';
        for (int i = from; i < n; i++) *o++ = digits[i];
    }
    return copy_out(buf, o - buf);
}

/* Convert checked number text. 1 if it's too large. */
static int text_to_f64(const char *s, int64_t n, double *out) {
    char small[64], *text = n < (int64_t)sizeof small ? small : malloc((size_t)n + 1);
    if (!text) rt_crash("out of memory", RT_NOWHERE);
    memcpy(text, s, (size_t)n);
    text[n] = 0;
    *out = strtod(text, NULL);
    if (text != small) free(text);
    return !isfinite(*out);
}

int rt_parse_f64(rt_str s, double *out, rt_error *err) {
    rt_str t = rt_str_trim(s);
    int64_t i = t.len && (t.ptr[0] == '-' || t.ptr[0] == '+'), n = 0;
    for (; i < t.len && t.ptr[i] >= '0' && t.ptr[i] <= '9'; i++) n++;
    int ok = n > 0;
    if (ok && i < t.len && t.ptr[i] == '.') {
        for (i++, n = 0; i < t.len && t.ptr[i] >= '0' && t.ptr[i] <= '9'; i++) n++;
        ok = n > 0;
    }
    if (ok && i < t.len && (t.ptr[i] == 'e' || t.ptr[i] == 'E')) {
        i++;
        if (i < t.len && (t.ptr[i] == '-' || t.ptr[i] == '+')) i++;
        for (n = 0; i < t.len && t.ptr[i] >= '0' && t.ptr[i] <= '9'; i++) n++;
        ok = n > 0;
    }
    if (!ok || i != t.len) {
        *err = quoted_error("not a number: ", s, "");
        return 1;
    }
    if (text_to_f64(t.ptr, t.len, out)) {
        *err = quoted_error("", t, " does not fit in f64");
        return 1;
    }
    return 0;
}

int rt_json_f64(rt_json *p, double *out) {
    char c = json_peek(p);
    int whole;
    if (c != '-' && !(c >= '0' && c <= '9')) return json_expected(p, "f64");
    int64_t start = p->i;
    if (json_number(p, &whole)) return 1;
    if (text_to_f64(p->s + start, p->i - start, out)) return json_fail(p, start, "this number does not fit in f64%s%s", "", "");
    return 0;
}

#define F64_FN(N, EXPR)                                                    \
    int rt_f64_##N(double a, double *out, rt_error *err, rt_at line) {       \
        (void)err, (void)line;                                             \
        *out = EXPR;                                                       \
        return 0;                                                          \
    }
F64_FN(round, round(a))
F64_FN(floor, floor(a))
F64_FN(ceil, ceil(a))
F64_FN(abs, fabs(a))

int rt_f64_sqrt(double a, double *out, rt_error *err, rt_at line) {
    (void)err;
    if (a < 0) rt_f64_crash(4, line);
    *out = sqrt(a);
    return 0;
}

int rt_f64_fixed(double a, int64_t digits, rt_str *out, rt_error *err, rt_at line) {
    (void)err;
    if (digits < 0 || digits > 100) rt_crash("digits must be between 0 and 100", line);
    char buf[440];
    int n = snprintf(buf, sizeof buf, "%.*f", (int)digits, a);
    *out = copy_out(buf, n);
    return 0;
}
