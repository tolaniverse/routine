/* std.json: a strict (RFC 8259) reader and writer. Included at the end of rt.c.
 *
 * Strings without escapes point into the text being read, like slices do.
 */

enum { JSON_MAX_DEPTH = 256 };

static int json_fail(rt_json *p, int64_t at, const char *fmt, const char *a, const char *b) {
    p->at = at;
    snprintf(p->msg, sizeof p->msg, fmt, a, b);
    return 1;
}

static char json_peek(rt_json *p) {
    while (p->i < p->n && strchr(" \t\r\n", p->s[p->i]) && p->s[p->i]) p->i++;
    return p->i < p->n ? p->s[p->i] : 0;
}

/* What is at the current position, for messages. */
static const char *json_found(rt_json *p) {
    char c = json_peek(p);
    if (p->i >= p->n) return "the end of the text";
    if (c == '"') return "a string";
    if (c == '{') return "an object";
    if (c == '[') return "a list";
    if (c == '-' || (c >= '0' && c <= '9')) return "a number";
    if (c == 't' || c == 'f') return "a bool";
    if (c == 'n') return "null";
    return "something that isn't JSON";
}

static int json_expected(rt_json *p, const char *what) {
    const char *found = json_found(p);
    return json_fail(p, p->i, "expected %s, found %s", what, found);
}

int rt_json_start(rt_json *p, rt_str text) {
    memset(p, 0, sizeof *p);
    p->s = text.ptr;
    p->n = text.len;
    for (int64_t i = 0; i < text.len;) {
        int n = utf8_len((const uint8_t *)text.ptr + i, text.len - i);
        if (!n) return json_fail(p, i, "not valid UTF-8%s%s", "", "");
        i += n;
    }
    return 0;
}

int rt_json_finish(rt_json *p) {
    json_peek(p);
    return p->i < p->n ? json_expected(p, "the end of the text") : 0;
}

rt_error rt_json_error(rt_json *p) {
    int line = 1, col = 1;
    for (int64_t i = 0; i < p->at && i < p->n; i++) {
        if (p->s[i] == '\n') line++, col = 1;
        else if (((unsigned char)p->s[i] & 0xC0) != 0x80) col++;
    }
    char buf[600];
    int n = snprintf(buf, sizeof buf, "%s%s%s (line %d, column %d)", p->path, p->path[0] ? ": " : "", p->msg, line, col);
    return (rt_error){copy_out(buf, n), NULL};
}

/* ---------- where an error is ---------- */

static int json_prefix(rt_json *p, const char *part) {
    char rest[sizeof p->path];
    memcpy(rest, p->path, sizeof rest);
    snprintf(p->path, sizeof p->path, "%s%s%.*s", part, rest[0] && rest[0] != '[' ? "." : "",
             (int)(sizeof rest - 130), rest);
    return 1;
}

int rt_json_in_field(rt_json *p, rt_str key) {
    char part[100];
    snprintf(part, sizeof part, "%.*s", (int)(key.len > 80 ? 80 : key.len), key.ptr);
    return json_prefix(p, part);
}

int rt_json_in_index(rt_json *p, int64_t i) {
    char part[32];
    snprintf(part, sizeof part, "[%lld]", (long long)i);
    return json_prefix(p, part);
}

static int json_about(rt_json *p, int64_t at, const char *before, rt_str name, const char *after) {
    char text[100];
    snprintf(text, sizeof text, "%s\"%.*s\"", before, (int)(name.len > 60 ? 60 : name.len), name.ptr);
    return json_fail(p, at, "%s%s", text, after);
}

int rt_json_bad_case(rt_json *p, rt_str got, rt_str type) {
    char after[80];
    snprintf(after, sizeof after, " is not a case of %.*s", (int)(type.len > 50 ? 50 : type.len), type.ptr);
    return json_about(p, p->i, "", got, after);
}

int rt_json_twice(rt_json *p, rt_str key) {
    return json_about(p, p->i, "field ", key, " is given twice");
}

int rt_json_missing(rt_json *p, rt_str key) {
    return json_about(p, p->i, "missing field ", key, "");
}

/* ---------- values ---------- */

static int json_word(rt_json *p, const char *w) {
    json_peek(p);
    int64_t n = (int64_t)strlen(w);
    if (p->n - p->i < n || memcmp(p->s + p->i, w, (size_t)n) != 0) return 0;
    p->i += n;
    return 1;
}

int rt_json_null(rt_json *p) {
    return json_word(p, "null");
}

int rt_json_bool(rt_json *p, bool *out) {
    if (json_word(p, "true")) *out = true;
    else if (json_word(p, "false")) *out = false;
    else return json_expected(p, "a bool");
    return 0;
}

static int64_t json_digits(rt_json *p) {
    int64_t start = p->i;
    while (p->i < p->n && p->s[p->i] >= '0' && p->s[p->i] <= '9') p->i++;
    return p->i - start;
}

/* Step over a number. *whole: no decimals and no exponent. */
static int json_number(rt_json *p, int *whole) {
    json_peek(p);
    int64_t start = p->i;
    *whole = 1;
    if (p->i < p->n && p->s[p->i] == '-') p->i++;
    int64_t first = p->i, n = json_digits(p);
    int ok = n > 0 && !(n > 1 && p->s[first] == '0');
    if (ok && p->i < p->n && p->s[p->i] == '.') {
        *whole = 0;
        p->i++;
        ok = json_digits(p) > 0;
    }
    if (ok && p->i < p->n && (p->s[p->i] == 'e' || p->s[p->i] == 'E')) {
        *whole = 0;
        p->i++;
        if (p->i < p->n && (p->s[p->i] == '+' || p->s[p->i] == '-')) p->i++;
        ok = json_digits(p) > 0;
    }
    return ok ? 0 : json_fail(p, start, "bad number%s%s", "", "");
}

int rt_json_int(rt_json *p, __int128 lo, __int128 hi, const char *type, __int128 *out) {
    char c = json_peek(p);
    if (c != '-' && !(c >= '0' && c <= '9')) return json_expected(p, type);
    int64_t start = p->i;
    int whole;
    if (json_number(p, &whole)) return 1;
    char text[48];
    int64_t len = p->i - start;
    snprintf(text, sizeof text, "%.*s%s", (int)(len > 40 ? 40 : len), p->s + start, len > 40 ? "..." : "");
    if (!whole) return json_fail(p, start, "expected %s, found %s", type, text);
    __int128 v = 0;
    int neg = c == '-';
    for (int64_t i = start + neg; i < p->i; i++) {
        if (v < (__int128)1 << 100) v = v * 10 + (p->s[i] - '0');
    }
    if (neg) v = -v;
    if (v < lo || v > hi) return json_fail(p, start, "%s does not fit in %s", text, type);
    *out = v;
    return 0;
}

static int json_hex4(rt_json *p, uint32_t *out) {
    uint32_t v = 0;
    for (int k = 0; k < 4; k++, p->i++) {
        char c = p->i < p->n ? p->s[p->i] : 0;
        int d = c >= '0' && c <= '9' ? c - '0' : c >= 'a' && c <= 'f' ? c - 'a' + 10 : c >= 'A' && c <= 'F' ? c - 'A' + 10 : -1;
        if (d < 0) return 1;
        v = v * 16 + (uint32_t)d;
    }
    *out = v;
    return 0;
}

/* Read a string; `out` may be NULL to only step over it. */
int rt_json_str(rt_json *p, rt_str *out) {
    if (json_peek(p) != '"') return json_expected(p, "a string");
    int64_t open = p->i++, start = p->i;
    int escaped = 0;
    for (;; p->i++) {
        if (p->i >= p->n) return json_fail(p, open, "this string never ends%s%s", "", "");
        char c = p->s[p->i];
        if (c == '"') break;
        if ((unsigned char)c < 0x20) return json_fail(p, p->i, "a string can't contain a raw line break or control character%s%s", "", "");
        if (c == '\\') {
            escaped = 1;
            p->i++;
        }
    }
    int64_t end = p->i;
    if (!escaped) {
        p->i = end + 1;
        if (out) *out = (rt_str){p->s + start, end - start};
        return 0;
    }
    /* Unescaped text is never longer than its source. */
    char *buf = rt_alloc(end - start);
    int64_t n = 0;
    for (p->i = start; p->i < end;) {
        char c = p->s[p->i++];
        if (c != '\\') {
            buf[n++] = c;
            continue;
        }
        int64_t at = p->i - 1;
        c = p->s[p->i++];
        static const char from[] = "\"\\/bfnrt", to[] = "\"\\/\b\f\n\r\t";
        if (c && strchr(from, c)) {
            buf[n++] = to[strchr(from, c) - from];
            continue;
        }
        uint32_t u, low;
        if (c != 'u' || json_hex4(p, &u)) return json_fail(p, at, "bad escape%s%s", "", "");
        if (u >= 0xD800 && u < 0xE000) {
            /* Characters beyond U+FFFF come as a pair of escapes. */
            int pair = u < 0xDC00 && p->i + 1 < p->n && p->s[p->i] == '\\' && p->s[p->i + 1] == 'u';
            if (pair) p->i += 2;
            if (!pair || json_hex4(p, &low) || low < 0xDC00 || low > 0xDFFF) return json_fail(p, at, "half a character%s%s", "", "");
            u = 0x10000 + ((u - 0xD800) << 10) + (low - 0xDC00);
        }
        if (u < 0x80) {
            buf[n++] = (char)u;
        } else if (u < 0x800) {
            buf[n++] = (char)(0xC0 | u >> 6);
            buf[n++] = (char)(0x80 | (u & 63));
        } else if (u < 0x10000) {
            buf[n++] = (char)(0xE0 | u >> 12);
            buf[n++] = (char)(0x80 | (u >> 6 & 63));
            buf[n++] = (char)(0x80 | (u & 63));
        } else {
            buf[n++] = (char)(0xF0 | u >> 18);
            buf[n++] = (char)(0x80 | (u >> 12 & 63));
            buf[n++] = (char)(0x80 | (u >> 6 & 63));
            buf[n++] = (char)(0x80 | (u & 63));
        }
    }
    p->i = end + 1;
    if (out) *out = (rt_str){buf, n};
    return 0;
}

int rt_json_open(rt_json *p, char open) {
    if (json_peek(p) != open) return json_expected(p, open == '[' ? "a list" : "an object");
    if (++p->depth > JSON_MAX_DEPTH) return json_fail(p, p->i, "nested too deeply%s%s", "", "");
    p->i++;
    return 0;
}

int rt_json_more(rt_json *p, char close, int first) {
    char c = json_peek(p);
    if (c == close) {
        p->i++;
        p->depth--;
        return 0;
    }
    if (first) return 1;
    if (c != ',') return -json_expected(p, close == ']' ? "`,` or `]`" : "`,` or `}`");
    p->i++;
    return 1;
}

int rt_json_key(rt_json *p, rt_str *out) {
    if (json_peek(p) != '"') return json_expected(p, "a field name in quotes");
    if (rt_json_str(p, out)) return 1;
    if (json_peek(p) != ':') return json_expected(p, "`:`");
    p->i++;
    return 0;
}

int rt_json_skip(rt_json *p) {
    char c = json_peek(p);
    int whole, more, first = 1;
    bool b;
    if (c == '"') return rt_json_str(p, NULL);
    if (c == '-' || (c >= '0' && c <= '9')) return json_number(p, &whole);
    if (c == 't' || c == 'f') return rt_json_bool(p, &b);
    if (c == 'n' && rt_json_null(p)) return 0;
    if (c != '[' && c != '{') return json_fail(p, p->i, "expected a value, found %s%s", p->i < p->n ? "something that isn't JSON" : "the end of the text", "");
    if (rt_json_open(p, c)) return 1;
    char close = c == '[' ? ']' : '}';
    while ((more = rt_json_more(p, close, first)) == 1) {
        rt_str key;
        first = 0;
        if (c == '{' && rt_json_key(p, &key)) return 1;
        if (rt_json_skip(p)) return 1;
    }
    return more < 0;
}

int rt_json_raw(rt_json *p, rt_str *out) {
    json_peek(p);
    int64_t start = p->i;
    if (rt_json_skip(p)) return 1;
    *out = (rt_str){p->s + start, p->i - start};
    return 0;
}

void *rt_json_grow(void *items, int64_t n, int64_t *cap, int64_t elem) {
    *cap = n ? n * 2 : 8;
    void *bigger = rt_alloc(*cap * elem);
    memset(bigger, 0, (size_t)(*cap * elem));
    if (n) memcpy(bigger, items, (size_t)(n * elem));
    return bigger;
}

/* ---------- writing ---------- */

void rt_jbuf_add(rt_jbuf *b, rt_str s) {
    if (s.len > b->cap - b->len) {
        int64_t cap = (b->len + s.len) * 2 + 64;
        char *bigger = realloc(b->ptr, (size_t)cap);
        if (!bigger) {
            free(b->ptr);
            rt_crash("out of memory", RT_NOWHERE);
        }
        b->ptr = bigger;
        b->cap = cap;
    }
    if (s.len) memcpy(b->ptr + b->len, s.ptr, (size_t)s.len);
    b->len += s.len;
}

void rt_jbuf_quote(rt_jbuf *b, rt_str s) {
    rt_jbuf_add(b, RT_STR("\"", 1));
    int64_t done = 0;
    for (int64_t i = 0; i < s.len;) {
        unsigned char c = (unsigned char)s.ptr[i];
        int n = utf8_len((const uint8_t *)s.ptr + i, s.len - i);
        if (n && c >= 0x20 && c != '"' && c != '\\') {
            i += n;
            continue;
        }
        rt_jbuf_add(b, (rt_str){s.ptr + done, i - done});
        char esc[8];
        if (!n) snprintf(esc, sizeof esc, "\\ufffd"); /* not valid UTF-8 */
        else if (c == '"' || c == '\\') snprintf(esc, sizeof esc, "\\%c", c);
        else if (c == '\n') snprintf(esc, sizeof esc, "\\n");
        else if (c == '\r') snprintf(esc, sizeof esc, "\\r");
        else if (c == '\t') snprintf(esc, sizeof esc, "\\t");
        else snprintf(esc, sizeof esc, "\\u%04x", c);
        rt_jbuf_add(b, (rt_str){esc, (int64_t)strlen(esc)});
        done = ++i;
    }
    rt_jbuf_add(b, (rt_str){s.ptr + done, s.len - done});
    rt_jbuf_add(b, RT_STR("\"", 1));
}

void rt_jbuf_int(rt_jbuf *b, __int128 v) {
    char buf[24];
    int n = v < 0 ? snprintf(buf, sizeof buf, "%" PRId64, (int64_t)v) : snprintf(buf, sizeof buf, "%" PRIu64, (uint64_t)v);
    rt_jbuf_add(b, (rt_str){buf, n});
}

void rt_jbuf_raw(rt_jbuf *b, rt_str text) {
    rt_json p;
    if (rt_json_start(&p, text) || rt_json_skip(&p) || rt_json_finish(&p)) {
        free(b->ptr);
        rt_crash("json.Raw holds text that isn't JSON", RT_NOWHERE);
    }
    rt_jbuf_add(b, text);
}

rt_str rt_jbuf_done(rt_jbuf *b) {
    rt_str s = copy_out(b->ptr, b->len);
    free(b->ptr);
    return s;
}
