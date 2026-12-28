/* map[K, V]. Included at the end of rt.c.
 *
 * Maps are values: `set` gives a new map and the old one stays as it was. To
 * make that cheap, maps share an append-only log of entries. A map sees the
 * first `len` of them; for each key the newest one it sees counts, and may be
 * a removal. `set` appends in place when the map is the log's newest version
 * (an atomic claim, as for list push), and otherwise copies what is live.
 *
 * Entries hang in hash chains, newest first, so finding a key skips whatever
 * is newer than the map. Entries past `len` may point to freed memory: never
 * look at their key or value.
 *
 * Overwriting: `m = m.set(k, v)` on a variable needs no new entry when only that
 * variable can see the old one. Whenever a map variable is read as a value
 * (which is how a second map that sees the same entries comes about), the
 * compiler calls rt_map_seal, and entries before `shared` never change again.
 * An overwritten entry stays where it is although its key was now set last, so
 * `seq` remembers the order, and rt_map_ordered puts it right before a loop.
 */

typedef struct {
    rt_str key;
    uint64_t hash;
    int32_t next; /* older entry in the chain, or -1 */
    int32_t removed;
    int64_t seq; /* when it was last set */
} map_entry; /* the value follows */

struct rt_mapbuf {
    _Atomic int64_t used;
    _Atomic int64_t shared; /* entries before this may be seen by several maps */
    _Atomic int unordered;  /* an entry before the last was overwritten */
    int64_t seq;            /* only the newest version of the map changes it */
    int64_t cap, mask, stride;
    _Atomic int32_t *heads;
    char *entries;
};

const char rt_int_mark[1] = {0};

static uint64_t map_k0, map_k1;
static pthread_once_t map_once = PTHREAD_ONCE_INIT;

static void map_seed(void) {
    uint64_t k[2] = {(uint64_t)now_ns(), (uint64_t)(uintptr_t)&k};
    FILE *f = fopen("/dev/urandom", "rb");
    if (f) {
        if (fread(k, sizeof k, 1, f) != 1) k[0] ^= (uint64_t)getpid();
        fclose(f);
    }
    map_k0 = k[0];
    map_k1 = k[1];
}

/* SipHash-1-3 with a random key, so nobody can send keys that all collide. */
#define ROTL(x, b) (((x) << (b)) | ((x) >> (64 - (b))))
#define SIP_ROUND                                                                \
    do {                                                                         \
        v0 += v1, v1 = ROTL(v1, 13), v1 ^= v0, v0 = ROTL(v0, 32);                \
        v2 += v3, v3 = ROTL(v3, 16), v3 ^= v2;                                   \
        v0 += v3, v3 = ROTL(v3, 21), v3 ^= v0;                                   \
        v2 += v1, v1 = ROTL(v1, 17), v1 ^= v2, v2 = ROTL(v2, 32);                \
    } while (0)

uint64_t rt_map_hash(rt_str key) {
    pthread_once(&map_once, map_seed);
    const char *p = key.ptr;
    int64_t n = key.len, value = key.len;
    if (key.ptr == rt_int_mark) {
        p = (const char *)&value;
        n = sizeof value;
    }
    uint64_t v0 = map_k0 ^ 0x736f6d6570736575ULL, v1 = map_k1 ^ 0x646f72616e646f6dULL;
    uint64_t v2 = map_k0 ^ 0x6c7967656e657261ULL, v3 = map_k1 ^ 0x7465646279746573ULL;
    uint64_t last = (uint64_t)n << 56, m;
    for (; n >= 8; p += 8, n -= 8) {
        memcpy(&m, p, 8);
        v3 ^= m;
        SIP_ROUND;
        v0 ^= m;
    }
    for (int64_t i = 0; i < n; i++) last |= (uint64_t)(unsigned char)p[i] << (8 * i);
    v3 ^= last;
    SIP_ROUND;
    v0 ^= last;
    v2 ^= 0xff;
    SIP_ROUND;
    SIP_ROUND;
    SIP_ROUND;
    return v0 ^ v1 ^ v2 ^ v3;
}

static map_entry *entry_at(const rt_mapbuf *b, int64_t i) {
    return (map_entry *)(b->entries + i * b->stride);
}

static int same_key(rt_str a, rt_str b) {
    if (a.len != b.len) return 0;
    return a.ptr == b.ptr || a.len == 0 || (a.ptr != rt_int_mark && memcmp(a.ptr, b.ptr, (size_t)a.len) == 0);
}

/* The newest entry for `key` that `m` sees, or -1. It may be a removal. */
static int64_t map_lookup(rt_map m, rt_str key, uint64_t hash) {
    if (!m.buf) return -1;
    int64_t i = atomic_load_explicit(&m.buf->heads[hash & (uint64_t)m.buf->mask], memory_order_acquire);
    while (i >= 0) {
        map_entry *e = entry_at(m.buf, i);
        if (i < m.len && e->hash == hash && same_key(e->key, key)) return i;
        i = e->next;
    }
    return -1;
}

void *rt_map_find(rt_map m, rt_str key) {
    return m.count ? rt_map_find_hashed(m, key, rt_map_hash(key)) : NULL;
}

void *rt_map_find_hashed(rt_map m, rt_str key, uint64_t hash) {
    int64_t i = map_lookup(m, key, hash);
    return i < 0 || entry_at(m.buf, i)->removed ? NULL : rt_map_val(m, i);
}

rt_str rt_map_key(rt_map m, int64_t i) {
    return entry_at(m.buf, i)->key;
}

void *rt_map_val(rt_map m, int64_t i) {
    return entry_at(m.buf, i) + 1;
}

int64_t rt_map_next(rt_map m, int64_t i) {
    for (; i < m.len; i++) {
        map_entry *e = entry_at(m.buf, i);
        if (!e->removed && map_lookup(m, e->key, e->hash) == i) return i;
    }
    return -1;
}

rt_map rt_map_sized(int64_t count, int64_t vsize) {
    int64_t cap = count < 8 ? 8 : count, slots = 8;
    if (cap > INT32_MAX) rt_crash("map is too large", RT_NOWHERE);
    while (slots < cap) slots *= 2;
    rt_mapbuf *b = rt_alloc(sizeof *b);
    atomic_init(&b->used, 0);
    atomic_init(&b->shared, 0);
    atomic_init(&b->unordered, 0);
    b->seq = 0;
    b->cap = cap;
    b->mask = slots - 1;
    b->stride = ((int64_t)sizeof(map_entry) + vsize + 7) & ~(int64_t)7;
    b->heads = rt_alloc(slots * (int64_t)sizeof *b->heads);
    for (int64_t i = 0; i < slots; i++) atomic_init(&b->heads[i], -1);
    b->entries = rt_alloc(cap * b->stride);
    return (rt_map){b, 0, 0};
}

/* Fill entry `i`, which the caller has claimed, and hang it in its chain. */
static void map_append(rt_mapbuf *b, int64_t i, rt_str key, uint64_t hash, const void *val, int64_t vsize) {
    map_entry *e = entry_at(b, i);
    _Atomic int32_t *head = &b->heads[hash & (uint64_t)b->mask];
    e->key = key;
    e->hash = hash;
    e->removed = !val;
    e->seq = b->seq++;
    e->next = atomic_load_explicit(head, memory_order_relaxed);
    if (val) memcpy(e + 1, val, (size_t)vsize);
    atomic_store_explicit(head, (int32_t)i, memory_order_release);
}

void rt_map_seal(rt_map m) {
    if (!m.buf) return;
    int64_t was = atomic_load_explicit(&m.buf->shared, memory_order_relaxed);
    while (was < m.len && !atomic_compare_exchange_weak(&m.buf->shared, &was, m.len)) {}
}

bool rt_map_touch(rt_map m, void *val) {
    rt_mapbuf *b = m.buf;
    map_entry *e = (map_entry *)val - 1;
    if ((char *)e < b->entries + atomic_load_explicit(&b->shared, memory_order_relaxed) * b->stride) return false;
    if (e->seq != b->seq - 1) {
        e->seq = b->seq++;
        atomic_store_explicit(&b->unordered, 1, memory_order_relaxed);
    }
    return true;
}

typedef struct {
    int64_t seq, i;
} map_place;

static int by_seq(const void *a, const void *b) {
    int64_t x = ((const map_place *)a)->seq, y = ((const map_place *)b)->seq;
    return (x > y) - (x < y);
}

/* A copy with only the live entries, in order, and room for `cap`. */
static rt_map map_rebuild(rt_map m, int64_t cap, int64_t vsize) {
    rt_map r = rt_map_sized(cap, vsize);
    if (!m.count) return r;
    map_place *at = malloc((size_t)m.count * sizeof *at);
    if (!at) rt_crash("out of memory", RT_NOWHERE);
    int64_t n = 0;
    for (int64_t i = rt_map_next(m, 0); i >= 0; i = rt_map_next(m, i + 1)) at[n++] = (map_place){entry_at(m.buf, i)->seq, i};
    if (atomic_load_explicit(&m.buf->unordered, memory_order_relaxed)) qsort(at, (size_t)n, sizeof *at, by_seq);
    for (int64_t k = 0; k < n; k++) {
        map_entry *e = entry_at(m.buf, at[k].i);
        map_append(r.buf, r.len++, e->key, e->hash, e + 1, vsize);
    }
    free(at);
    atomic_store(&r.buf->used, r.len);
    r.count = r.len;
    return r;
}

rt_map rt_map_ordered(rt_map m) {
    if (!m.buf || !atomic_load_explicit(&m.buf->unordered, memory_order_relaxed)) return m;
    return map_rebuild(m, m.count, m.buf->stride - (int64_t)sizeof(map_entry));
}

rt_map rt_map_put(rt_map m, rt_str key, const void *val, int64_t vsize) {
    return rt_map_put_hashed(m, key, rt_map_hash(key), val, vsize);
}

rt_map rt_map_put_hashed(rt_map m, rt_str key, uint64_t hash, const void *val, int64_t vsize) {
    int64_t old = map_lookup(m, key, hash);
    int had = old >= 0 && !entry_at(m.buf, old)->removed;
    if (!val && !had) return m;
    int64_t count = m.count + (val ? !had : -1), expect = m.len;
    if (!m.buf || m.len == m.buf->cap || !atomic_compare_exchange_strong(&m.buf->used, &expect, m.len + 1)) {
        /* Twice what is live, so the copying pays for itself. */
        m = map_rebuild(m, (m.count + 1) * 2, vsize);
        atomic_store(&m.buf->used, m.len + 1);
    }
    map_append(m.buf, m.len, key, hash, val, vsize);
    return (rt_map){m.buf, m.len + 1, count};
}
