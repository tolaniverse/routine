# Language tests

These tests are the definition of "the compiler is correct". Each one is a small
`.rn` program that says, in its own comments, what should happen.

Run them all:

```
cargo run -- test             # everything under tests/
cargo run -- test tests/m1    # one milestone
cargo run -- test tests/m1/variables/not_mut.rn   # one file
```

## Writing a test

Pick one of three expectations.

**It prints something.** A header block at the very top of the file:

```
# expect-output:
# Hello, tolani
mod main
...
```

Each `# ` line is one line of expected output. A bare `#` is an empty line.
The output must match exactly.

**It must not compile.** Put `# error: <message>` at the end of the line that is
wrong:

```
rn main {
    name = "tolani"
    name = "ada"            # error: `name` is not mut
}
```

The compiler must report an error **on that line** whose message **contains**
that text. A test can have several `# error:` lines.

**It must crash.** A header line:

```
# expect-crash: overflow
```

The program must exit with a non-zero code and print `crash: overflow` to stderr.
(Runtime convention: crashes print `crash: <kind>` to stderr and exit with
code 101.)

**It exits with an error.** Header lines, usable together with `expect-output`:

```
# expect-exit: 1
# expect-stderr: error: disk is full
```

A `# stdin:` block, written like `# expect-output:`, is what the program can read
with `io.in()`. Without one there's nothing to read.

`expect-exit` checks the exit code (default 0); `expect-stderr` checks that
stderr contains the text.

A test may run for 10 seconds. `ROUTINE_TEST_TIMEOUT=60` allows more, for slow
builds such as with sanitizers.

**It must not compile, because of another file.** When the error is in a
package's file or in `routine.mod`, a header line:

```
# expect-error: may use nothing
```

The compiler must fail with an error, anywhere, that contains the text.

## Folders

| Folder | Milestone |
|---|---|
| `m1/` | Basics: variables, `mut`, numbers, strings, `if`, `for`, routines |
| `m2/` | Errors, overflow, structs, unions, `match` |
| `m3/` | `spawn { }`, per-routine memory |
| `m4/` | Inboxes, `first { }`, `spawn first { }`, supervision |
| `m5/` | Capabilities, standard library |
| `m6/` | Bits, strings, slices, stack overflow |
| `m7/` | Loop control, comparing unions |
| `m8/` | `match` on literals, character literals |
| `m9/` | Union alternatives, `push`, symlinks |
| `m10/` | `net.fetch` URL and capability checks, leaving loops from `catch` |
| `m11/` | Sockets, ownership, UDP, DNS, HTTP requests, `net.listen` |
| `m12/` | `std.json`, pure default values |
| `m13/` | Memory of long-running loops |
| `m14/` | `f64`, maps, both in JSON |
| `m15/` | Bugs found by fuzzing and bug hunts |
| `m16/` | Ping, probes, interfaces (on Linux, needs `net.ipv4.ping_group_range` to allow your user) |
| `m17/` | Programs of several files. Files with no `rn main` and no expectations are parts of other tests, and are skipped |
| `m18/` | Generics |
| `m19/` | Capability parameters |
| `m20/` | `std.list` and `std.jobs` |
| `m22/` | Traces |
| `m23/` | Reading stdin |
| `m24/` | Interfaces, and routines that share a name |
| `m25/` | Packages: routine.mod, names, grants (git fetching is tested in src/pkg/tests.rs) |
| `net/` | `net.fetch` against a local server; run `tests/net/run.sh` (needs python3, openssl, internet) |

When you find a bug, add a test file for it before it gets fixed.
