# Design: subroutines smaller than goroutines

Status: built in December 2026, including `start`, but not released yet. The goal of
1 million waiting connections in under 1 GB has not been shown. The rest of this
note is the original proposal.

## Why

The tinyurl test (`examples/tinyurl/REPORT.md`) showed that a subroutine waiting
on a socket holds an OS thread, so a server can't have a subroutine per
connection, and more workers made it slower. Measured on this Mac:

| | Go 1.27 | Routine 0.8.0 | Target |
|---|---:|---:|---:|
| Start and join 1M (binary tree) | 0.53 s | 23.8 s (155 s in the kernel) | under 1 s |
| Memory for that tree | 330 MB | 7.8 MB | stay small |
| Waiting at once | 1M in 1.33 GB | about 4,000 (a thread each) | 1M in under 1 GB |

Goals: start and join in under 1 µs; under 2 KB for a waiting subroutine; 1
million waiting connections in under 1 GB; a server written as one subroutine
per connection. Programs don't change, except for one new statement (`start`).

## How it works today

`runtime/rt.c`: worker threads with 8 MB stacks take tasks from one list under
one lock. A task runs to completion on the thread that took it. A parent waiting
at `}` runs its own pending children inline. Every wait (socket, inbox, sleep,
`}`) blocks the thread, and the runtime starts another thread so work goes on,
up to 4,096. Socket waits wake every 100 ms to check for being stopped.

## The design

### 1. Waiting gives up the thread, keeping only the stack it uses

Each worker thread runs code on one big stack of its own (8 MB, with a guard
page). Subroutines run on it like function calls, as today. When one has to
wait, the runtime copies the part of the stack in use, from the current stack
pointer to the top, into a buffer sized to fit, and the thread goes on with
other work. When the wait is over, the bytes are copied back to the same
addresses and the subroutine goes on.

- A subroutine that never waits never has a stack of its own: starting and
  finishing it costs about what a function call and a queue push cost.
- A waiting subroutine costs the bytes of stack it was using (typically a few
  hundred, a few KB at most) plus its task record. That is how it gets under
  Go's 2 KB minimum.
- Because it comes back at the same addresses, pointers into the stack stay
  valid. The price: **a subroutine that has waited goes on on the same
  thread.** It can't move to an idle thread. Subroutines that haven't started
  yet can run anywhere, and that is where most balancing happens.
- A parent that runs a child inline and then the child waits: the whole run of
  frames from the child up to the top is saved together and comes back
  together. (The parent is waiting on that child anyway.)
- Switching is a few instructions of assembly per platform (arm64 and x86-64,
  macOS and Linux), not `swapcontext`, which makes a system call.
- Stack overflow is still caught by the guard page and contained as today.

### 2. One poller for every socket

One kqueue (macOS) or epoll (Linux) per process. A subroutine waiting for a
socket registers it and parks; the poller puts it back on its thread's queue
when the socket is ready or the deadline passes. Timeouts, `sleep` and
`after` share one timer heap. Being stopped wakes the subroutine at once,
with no 100 ms checks.

All workers accepting on one listener no longer all wake for one connection:
the poller wakes one.

### 3. Waits that can't be parked go to helper threads

File reads and writes, DNS lookups, HTTP through libcurl, running commands and
`io.in` block inside the system. A subroutine doing one of these parks, a small
pool of helper threads does the call, and the subroutine is woken with the
result. So worker threads never block, and there are as many as cores.

### 4. Fast queues

Each worker thread gets its own queue; new subroutines go on the queue of the
thread that started them, and idle threads take from others (work stealing).
The global lock and broadcasts go. Waking an idle thread happens only when
there is work and nobody is awake to take it.

### 5. Long loops yield

A subroutine that computes without waiting would keep its parked siblings on
the same thread waiting. Loops already check for being stopped every 1024
passes; they will also give up the thread there if they have run for more than
about 10 ms and something on the same thread is ready.

### 6. Task records get small

A task record is allocated when it starts (not on the parent's stack, so it can
outlive the line that started it), holds only what every task needs, and its
memory arena gets its first block when it first allocates.

## The language: `start`

```
for {
    c = l.accept()?
    start serve(c)
}
```

- `start f(args)` runs `f` as a subroutine and goes on at once. Nothing waits for
  it at the next line or the next `}`.
- **It belongs to the routine that started it.** That routine waits for the
  subroutines it started before it returns, and when it is stopped or crashes,
  they are stopped. So nothing outlives its parent, and the supervision tree
  (`kill -USR1`) shows them. A routine that wants to go on without waiting puts
  its `start`s in a subroutine of their own.
- The started routine must not return an error: it handles its own. A crash
  is contained, printed to stderr with its trace, and doesn't stop the parent.
- Supervision works as in `spawn`: `start restart(on-error) worker(jobs)`.
- Arguments are copied into the new subroutine's memory, since the parent may
  free its own (a loop pass ends). Sockets passed to it move to it.
- Capabilities: as with `spawn`, the started routine must fit inside the parent's.
- A pool whose size is known only at run time becomes
  `for i in 0..n { start worker(l) }`.

## Risks

1. **Waiting subroutines stay on their thread.** A thread busy computing delays
   the ones parked on it, at most until its next loop check (about 10 ms). Tests
   measure worst-case latency with a busy thread.
2. **Sanitizers.** AddressSanitizer and ThreadSanitizer need to be told about
   stack switches (`__sanitizer_start_switch_fiber`, `__tsan_switch_to_fiber`).
   Without that, the gate's sanitizer runs would give false reports.
3. **C code that keeps stack addresses in other threads' hands.** The runtime
   must never give another thread a pointer into a subroutine's stack while it
   is parked (copy into the task record instead). Generated code doesn't.
4. **Deep recursion that waits** saves a large stack. That's correct, just not
   small. Recursion depth limits stay as they are.

## Steps, each measured and tested before the next

1. Stack switching and copying, parking for inboxes, `sleep` and `}`. Measure
   the tree and parked benchmarks against Go.
2. The poller for sockets; helper threads for files, DNS, curl, commands, stdin.
3. Per-thread queues and stealing; small task records. Measure again.
4. `start`, in SPEC, tests and the compiler. Rewrite tinyurl with one
   subroutine per connection and repeat the load test.
5. Sanitizer support, the full gate, and a release.

Benchmarks live in `bench/` with Go equivalents, and are run on every step.
