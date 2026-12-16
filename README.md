# Routine

A compiled, memory-efficient systems language for background work, batch
processing, network services, shells, and agent work that can be audited.

```
mod main

import std.io

## Greets the user, then doubles a number.
rn main {
    name = "tolani"
    io.out("Hello, $name")

    i8 answer = double(2, 3) catch (e) {
        io.err(e)
        return
    }
    io.out("answer: $answer")
}

## Squares x, then multiplies by y.
rn double(i8 x, i8 y) <- i8 | error {
    return checked((x ** 2) * y)?
}
```

- **Routines and subroutines.** `rn` defines code; `spawn` runs it isolated,
  supervised by its parent.
- **No leaks.** Every subroutine lives inside one supervision tree.
- **Errors are values.** `catch`, `?`, and crashes handled by supervisors.
- **No GC, no data races.** Each routine owns its memory; nothing writable is shared.
- **Capabilities.** Routines declare what they may touch (`uses fs.read("./photos")`).

The full design is in [SPEC.md](SPEC.md).

## Install

```
cargo install routine-lang
```

You need Rust and a C compiler (`cc`): `xcode-select --install` on macOS,
`apt install gcc libc6-dev` on Debian and Ubuntu. Works on macOS and Linux. Then:

```
cat > hello.rn <<'END'
import std.io

rn main {
    io.out("Hello from Routine")
}
END
routine run hello.rn
```

## Status

Pre-alpha. The compiler is being built milestone by milestone, test-first.
See [tests/README.md](tests/README.md).

| Milestone | Scope | Status |
|---|---|---|
| 1 | Variables, `mut`, integers, strings, `if`, `for`, routines | Done (41 tests) |
| 2 | Errors, `checked`/`wrap`, structs, unions, `match`, `\| none`, lists, closures | Done (56 tests) |
| 3 | `spawn { }`, scheduler on all cores, per-routine memory, contained crashes | Done (24 tests) |
| 4 | Inboxes, `first`, `spawn first`, supervision, durations, scratch memory | Done (35 tests) |
| 5 | Capabilities, `fs`/`net`/`proc`/`env`, `routine doc` | Done (27 tests) |
| 6 | Bit operators, string indexing/slicing/methods, list slices, parsing numbers, clean stack overflow | Done (34 tests) |
| 7 | `break`/`continue`, comparing simple unions, `examples/logstats.rn` | Done (8 tests) |
| 8 | `match` on strings and numbers, character literals, live tree (`kill -USR1`) | Done (8 tests) |
| 9 | Union alternatives in `match`, O(n) `push`, symlink-safe path capabilities | Done (8 tests) |
| 10 | HTTPS with `net.fetch`, `continue`/`break` in `catch` | Done (8 tests, plus `tests/net/run.sh`) |
| 11 | `std.net` in layers: DNS, TCP, UDP, TLS, full HTTP requests; `net.listen` capability | Done (18 tests) |
| 12 | `std.json`: parse into your own types, write them back | Done (13 tests) |
| 13 | Steady memory in long-running loops; language server | Done (1 test, plus unit tests) |
| 14 | `f64` and `map[K, V]`, also in JSON | Done (16 tests) |
| 15 | Fixes from bug hunting: name clashes with C, characters in `${...}`, nested options in `match`, file checks that links could escape, slow loops with large state | Done (11 tests) |
| 16 | Ping, ICMP probes, network interfaces; installable with cargo | Done (6 tests) |
| 17 | Programs of several files: modules, `pub`, imports | Done (15 tests) |
| 18 | Generic routines and types | Done (40 tests) |
| 19 | Capability parameters: `uses C` | Done (12 tests) |
| 20 | `std.list` and `std.jobs`, written in Routine | Done (5 tests) |
| 21 | `routine fmt`, and tidying files on save in editors | Done (unit tests) |

## Editors

Colors, errors as you type, hover and completion for Neovim, VS Code and any
other LSP editor, and compiler feedback for OpenCode's agent: see [editors/README.md](editors/README.md).

## Runtime settings

| Variable | Effect |
|---|---|
| `ROUTINE_THREADS=N` | Threads to use (default: one per core) |
| `ROUTINE_DEBUG=1` | Report every subroutine as it ends |
| `ROUTINE_PROFILE=file` | Write per-routine time and memory to `file` at exit |
| `ROUTINE_LOOP_MEMORY=N` | Bytes a loop may use before tidying up (default 262144) |
| `kill -USR1 <pid>` | Print the live supervision tree to stderr |

## Building from source

Needs Rust (1.85+) and a C compiler (`cc`; override with `ROUTINE_CC`).

```
cargo build
cargo run -- test           # run the language tests
cargo run -- check hello.rn # report errors without building
cargo run -- run hello.rn   # compile and run a program
cargo run -- run examples/github.rn            # call a JSON API
cargo run -- run examples/netcheck.rn          # check a host layer by layer
cargo run -- run examples/traceroute.rn github.com
cargo run -- run examples/interfaces.rn
cargo run -- run examples/jobs.rn              # retry, parallel map and sort from the library
cargo run -- run examples/uptime/main.rn       # a program of several files
cargo run -- doc examples/filesize.rn --run   # docs, capabilities, measurements
```

Compiler: Rust. Output: C, built with the system C compiler. Runtime: C (`runtime/`).

| Path | Role |
|---|---|
| `src/lexer.rs` | Text to tokens |
| `src/parser.rs` | Tokens to syntax tree |
| `src/check.rs` | Types, `mut`, unused variables, returns |
| `src/generic.rs` | Type arguments, and one version per set of them |
| `src/std/` | `std.list` and `std.jobs`, in Routine |
| `src/emit.rs` | Syntax tree to C |
| `src/doc.rs` | `routine doc` |
| `src/lsp.rs`, `editors/` | `routine lsp` and editor plugins |
| `src/fmt.rs` | `routine fmt` |
| `src/testrun.rs` | `routine test` |
| `src/netlib.rs`, `runtime/net.inc`, `runtime/icmp.inc` | `std.net` |
| `runtime/json.inc` | `std.json` |
| `runtime/float.inc`, `runtime/map.inc` | `f64`, `map` |
| `runtime/` | Scheduler, per-routine memory, crashes, checked arithmetic, strings, I/O |

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.

See [CONTRIBUTING.md](CONTRIBUTING.md) to get involved.
