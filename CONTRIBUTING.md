# Contributing to Routine

Thanks for helping. Routine is built test-first: the `.rn` files under
`tests/` define what the language does, and the compiler is correct when they
all pass.

## The one rule

**Write a failing test before changing the compiler.** A bug report or a new
feature starts as a small `.rn` file under `tests/` that says, in comments,
what should happen. See [tests/README.md](tests/README.md) for the format
(`# expect-output:`, `# error:`, `# expect-crash:` ...).

## Setup

You need Rust (stable) and a C compiler (`cc`, or set `ROUTINE_CC`).

```
cargo build
cargo test               # Rust unit tests
cargo run -- test        # all language tests
cargo run -- test tests/m4/inbox     # one folder
ROUTINE_THREADS=1 cargo run -- test  # the scheduler on a single thread
```

## Where things live

| Path | Role |
|---|---|
| `SPEC.md` | The language design. Change it together with the tests. |
| `src/lexer.rs`, `src/parser.rs` | Text to syntax tree |
| `src/check.rs` | Types, `mut`, errors, capabilities |
| `src/emit.rs` | Syntax tree to C |
| `src/doc.rs` | `routine doc` |
| `src/std/` | The parts of the standard library written in Routine |
| `runtime/` | Scheduler, memory, inboxes, standard library (C) |
| `tests/` | Language tests; see [tests/README.md](tests/README.md) |
| `examples/` | Programs to run, up to a [container scheduler](examples/scheduler) with its own README |
| `site/` | The website. `python3 site/build.py target/debug/routine` builds it into `site/dist` from the docs in this repository |
| `editors/` | Editor support |
| `bench/` | Benchmarks, with the same programs in Go |
| `design/` | Longer design notes |

## Language changes

Changes to syntax or semantics start as an issue that shows real code
before and after. Most of the design is in `SPEC.md`'s numbered decisions;
please say which one you'd change and why.

## Concurrency changes

Changes to `runtime/rt.c` should pass the suite at several thread counts
(`ROUTINE_THREADS=1`, `2`, `8`, `32`) and, ideally, under ThreadSanitizer:

```
cc -g -O1 -std=c11 -pthread -fsanitize=thread -I runtime build/tests/<test>.c runtime/rt.c -lm -o /tmp/t && /tmp/t
```

## License

By contributing, you agree your contributions are licensed under the
project's dual MIT / Apache-2.0 license.
