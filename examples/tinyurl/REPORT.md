# TinyURL under load: Postgres, no application cache

December 2026. MacBook (8 cores, 8 GB), Postgres 17 in Docker (OrbStack) on the same
machine. k6 on the same machine selects redirects from the first 100,000 links:
90% redirects (`GET /<code>`),
10% new links (`POST /shorten`). Every request is one Postgres query.

## One subroutine per client connection (`5327d49`)

With 200 keep-alive clients, TinyURL handled **9,487 requests/s with no
observed failures**, using 52.1 MB of server memory and 64 Postgres connections.
With 1,000 keep-alive clients, it handled 6,989 requests/s with 0.85% failures.
Opening a new connection per request at that load still failed 15.97% of the time.

`start` lets the accept loop take the next client while the previous handler
waits. Handlers borrow a database connection from an inbox for each request.
All six runs used the same 64 database connections.

| Clients | Keep-alive | Requests/s (including failures) | Median ms | p95 ms | p99 ms | Failed % | Peak server RSS MB |
|---:|:---:|---:|---:|---:|---:|---:|---:|
| 50 | yes | 9,981 | 1.7 | 11.1 | 73.8 | 0 | 22.7 |
| 50 | no | 7,250 | 2.0 | 15.3 | 202.3 | 0 | 17.3 |
| 200 | yes | 9,487 | 3.2 | 45.5 | 263.5 | 0 | 52.1 |
| 200 | no | 6,208 | 6.4 | 177.5 | 485.4 | 0.33 | 59.2 |
| 1,000 | yes | 6,989 | 5.0 | 206.4 | 5,085.7 | 0.85 | 120.5 |
| 1,000 | no | 3,633 | 18.8 | 885.9 | 7,854.6 | 15.97 | 120.5 |

At 200 keep-alive clients, the old 64-worker server counted 14,107 requests/s,
but only about 3,950/s succeeded. The old **256-worker** server handled 12,139/s
without failures, faster than `start` at that load, using four times as many
database connections. The gain here is serving more clients with a fixed
database pool. These are individual runs; the benchmark changes both the
runtime and the server and does not isolate the cost of starting a subroutine.
RSS excludes Postgres and k6.

## Routine 0.8.0 baseline: fixed workers

- **Up to about 13,000 requests per second, all correct**, when clients reuse
  connections and there are no more clients than workers. Median under 2 ms.
- **Clients beyond the worker count get refused.** Each worker serves one
  connection at a time. The others wait in the system's accept queue, which
  macOS caps at 128. Past that, connections are reset: 60 to 80% of requests
  failed at 200 and 1,000 clients with 64 workers.
- **More workers made it slower.** A Routine subroutine that waits on the
  network holds an OS thread. 512 workers are 529 threads, use 16% CPU while
  idle, and all wake for each new connection. Without keep-alive, 50 clients
  got 7,400 req/s from 64 workers, but 2,950 from 512, at 450% CPU.
- **Memory is fine:** 15 to 90 MB, growing with workers, not with requests.
- **Postgres wasn't the limit.** It answered in well under a millisecond; the
  connections it needed equal the workers (64 to 512).

So spawning a subroutine per request wouldn't help yet: it would mean a thread
per connection, which is what hurt at 512 workers. That has to change first.

## Numbers

`reuse`: clients keep their connection (keep-alive) or open one per request.
`fail%`: requests that failed or got the wrong answer. Memory is the server's
peak; CPU is its peak (800% = all 8 cores).

| workers | clients | reuse | req/s | median ms | p95 ms | p99 ms | fail % | memory MB | CPU % |
|---:|---:|:---:|---:|---:|---:|---:|---:|---:|---:|
| 64 | 50 | yes | **11,697** | 1.1 | 8.3 | 68 | 0 | 20 | 68 |
| 64 | 50 | no | 7,414 | 1.7 | 14.7 | 202 | 0 | 15 | 127 |
| 64 | 200 | yes | 14,107 | 0.0 | 10.0 | 139 | **72** | 14 | 23 |
| 64 | 200 | no | 13,389 | 0.0 | 56.1 | 215 | **59** | 19 | 50 |
| 64 | 1000 | yes | 13,721 | 0.0 | 13.1 | 146 | **82** | 17 | 17 |
| 64 | 1000 | no | 16,090 | 0.0 | 65.1 | 176 | **79** | 18 | 24 |
| 256 | 50 | yes | **12,997** | 1.2 | 7.9 | 33 | 0 | 30 | 108 |
| 256 | 50 | no | 4,845 | 3.9 | 25.0 | 204 | 0 | 25 | 383 |
| 256 | 200 | yes | **12,139** | 1.7 | 66.5 | 211 | 0 | 52 | 88 |
| 256 | 200 | no | 6,542 | 3.4 | 205 | 603 | 0 | 60 | 236 |
| 256 | 1000 | yes | 8,171 | 0.0 | 87.5 | 364 | **76** | 86 | 20 |
| 256 | 1000 | no | 10,661 | 0.0 | 219 | 613 | **72** | 90 | 37 |
| 512 | 50 | yes | 10,559 | 1.6 | 10.2 | 53 | 0 | 41 | 136 |
| 512 | 50 | no | 2,954 | 7.8 | 37.5 | 206 | 0 | 35 | 453 |
| 512 | 200 | yes | 8,816 | 2.6 | 203 | 255 | 0 | 62 | 122 |
| 512 | 200 | no | 3,316 | 12.7 | 224 | 623 | 0 | 68 | 407 |
| 512 | 1000 | yes | 5,760 | 0.0 | 261 | 863 | **72** | 89 | 32 |
| 512 | 1000 | no | 6,540 | 0.0 | 341 | 1452 | **70** | 89 | 39 |

Rows with failures have high req/s and a median of 0 ms because most of what
k6 counted were instant refusals, not answers.

## What went wrong, and why

**1. Refused connections.** k6: `dial tcp 127.0.0.1:8080: connect: connection
reset by peer`. A worker serves a keep-alive client until the client leaves,
so with 64 workers and 200 clients, 136 wait to be accepted. The runtime asks
for a queue of 512 (`listen(fd, 512)` in `runtime/net.inc`), but macOS cuts it to
`kern.ipc.somaxconn` = 128. Linux allows more, but the problem is the same:
waiting clients are never served while others hold every worker.

**2. Threads.** `wait_fd` in `runtime/net.inc` waits in `poll()` on the
subroutine's own thread, and `block_begin` adds a thread so the others can keep
running. So every subroutine waiting on a socket is an OS thread:

| workers | threads when idle | CPU when idle |
|---:|---:|---:|
| 64 | 73 | 0% |
| 512 | 529 | 16% |

All workers `poll()` the same listening socket, so each new connection wakes all
of them and one wins (a thundering herd). And each waiting thread wakes every
100 ms to check whether it was stopped. Both cost more as workers grow, which
is why 512 workers did worst without keep-alive.

**3. The server's own errors** (stderr) were the clients leaving early:
`cannot write: Broken pipe` and `cannot read: Connection reset by peer`, a few
hundred over the whole run. No crashes and no restarts.

## What the language made awkward

Found while writing `pg.rn` (a Postgres client in Routine, about 150 lines) and
`main.rn`:

1. **No constants**: `const DB_PORT = 5433` isn't possible; it took a routine.
2. **`match` isn't an expression**: `head = match ... { }` had to become a
   `mut` variable set in each arm.
3. **No loop with a condition**: no `for i < n { }`; it took `for { }` with `break`.
4. **No `lower()` on text**: written by hand.
5. **A pool size known only at run time needs recursion**: a `spawn` block's
   lines are written out, so `pool(l, n)` splits in two until one is left.
6. **Libraries can't narrow `net` to their caller's host**: `pg.connect(host,
   port)` has to say `uses net`, so the app can't limit it to
   `net("127.0.0.1:5433")`.
7. **Smaller**: `catch -> value` (not `catch value`) for a fallback; joining
   text needs `import std.list`.

What worked well: the binary protocol with `read_exact`, bit operators and
slices; errors that had to be handled; restarting workers; and the compiler's
messages, which said what to do each time.

## What to change

1. **Subroutines that wait on sockets shouldn't hold a thread.** Waiting
   subroutines should be parked, with one poller per process (kqueue on macOS,
   epoll on Linux) waking them when their socket is ready, and stops delivered
   by waking them rather than every-100 ms checks. This is the change that makes
   the rest possible.
2. **Then, a subroutine per connection**: a way to start one that the parent
   doesn't wait for, supervised by the parent and stopped with it, so a server
   is `for { c = l.accept()?; start serve(c) }`. Every client is served, and no
   pool size has to be guessed.
3. **One task accepts, not all of them**, which ends the thundering herd.
4. The language items above: `const`, `match` as an expression, `for cond { }`,
   `lower()`/`upper()`, narrowing `net` through parameters.
5. **`std.cache`** next, and measure this again with it.

## Running it

```
docker run -d --name tinyurl-pg -p 127.0.0.1:5433:5432 \
  -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=tinyurl postgres:17 -c max_connections=2000
routine build examples/tinyurl/main.rn
./build/examples_tinyurl_main 8080             # for the old server: 8080 64
```

Use a `routine` CLI built from `5327d49` for the `start` server. On a fresh
database, once the server has created its table, seed the IDs the load script
will request. Run k6 from a second terminal:

```
docker exec tinyurl-pg psql -U postgres -d tinyurl -c \
  "insert into links (url) select 'https://example.com/' || i from generate_series(1,100000) as i"
k6 run -e VUS=50 -e REUSE=1 examples/tinyurl/load.js
```
