# Routine

Routine is a small compiled language for programs that run in the background:
batch jobs, queue workers, network services and scripts.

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

- `spawn { }` runs its lines in parallel and waits for all of them.
- If a subroutine crashes, the others keep running. Its parent can restart it.
- Errors are ordinary values. The compiler rejects code that ignores one.
- A routine can only use the files, hosts, commands and environment variables
  that it declares, for example `uses fs.read("./photos")`.
- There is no garbage collector. Each routine has its own memory, which is freed
  when it ends.

Documentation: https://tolaniverse.github.io/routine/. [SPEC.md](SPEC.md) describes
the whole language.

## Install

```
cargo install routine-lang
```

You need Rust 1.88 or newer and a C compiler (`cc`): `xcode-select --install` on
macOS, `apt install gcc libc6-dev` on Debian and Ubuntu. Works on macOS and
Linux. Then:

```
cat > hello.rn <<'END'
import std.io

rn main {
    io.out("Hello from Routine")
}
END
routine run hello.rn
```

## Commands

| Command | What it does |
|---|---|
| `routine run file.rn` | Compiles the program and runs it |
| `routine build file.rn` | Compiles it to a program in `./build` |
| `routine check file.rn` | Reports errors without building anything |
| `routine fmt` | Formats your code |
| `routine test` | Runs your tests |
| `routine doc file.rn` | Prints documentation made from the code |
| `routine lsp` | The language server. Your editor starts it |
| `routine init` | Starts a project with a `routine.mod` |
| `routine add github.com/acme/shared` | Adds a package |
| `routine remove shared` | Removes a package |
| `routine update` | Moves packages to their newest version with the same MAJOR |
| `routine fetch` | Updates `routine.lock` and downloads packages |
| `routine --version`, `routine --help` | The version, and a list of commands |

### `routine run`

```
routine run greet.rn ada bob
```

Everything after the file name goes to your program, which reads it with
`env.args()`. `routine run` ends with your program's exit code: 0 if it went
well, 1 if `main` returned an error, 101 if it crashed. For both, it prints the
calls that led there. If the program doesn't
compile, you get the errors and exit code 1.

For a program of several files, give the file that has `rn main`.

### `routine build`

```
routine build greet.rn
./build/greet ada
```

This makes a native program. You can copy it to another computer with the same
system and processor; that one doesn't need Routine. To use a different C
compiler, set `ROUTINE_CC`.

### `routine check`

```
$ routine check greet.rn
error: line 2: `x` is never used
```

If there are no errors, it prints nothing and exits with 0. That's as close to
praise as it gets. It also works on a file that belongs to a module and has no
`rn main`.

### `routine fmt`

```
routine fmt                 # every .rn file in this folder and below
routine fmt greet.rn src    # only these files and folders
routine fmt --check         # change nothing, list files that need formatting
```

It prints the names of the files it changed. With `--check`, the exit code is 1
if a file needs formatting, so you can use it in CI. `routine fmt -` reads from
stdin and writes to stdout.

### `routine test`

```
routine test                # every test in ./tests
routine test tests/api      # one folder
routine test tests/a.rn     # one file
```

A test is a program that says in comments what should happen. This one passes if
it prints `hello`:

```
# expect-output:
# hello
import std.io

rn main {
    io.out("hello")
}
```

Other tests start with `# expect-crash: index out of bounds` or have
`# error: is never used` at the end of a line that shouldn't compile. See
[tests/README.md](tests/README.md) for all of them.

### `routine doc`

```
routine doc greet.rn > greet.md
routine doc greet.rn --run
```

It prints Markdown with every routine, its `##` comments, what it can access, and
what it starts with `spawn`. With `--run`, it also runs the program and adds how
long each routine took and how much memory it used.

### Packages

```
routine init                                  # routine.mod, main.rn, tests/
routine add github.com/acme/shared            # the newest version
routine add gitlab.com/team/json-x@v0.3 as jsonx
routine add git.acme.internal/platform/queue@main
routine update                                # newer versions, same MAJOR
routine fetch --locked                        # in CI: fail if routine.lock is out of date
```

A package is a git repo, or a folder in one, on GitHub, GitLab, Bitbucket or
any server git can reach over https. Versions are git tags like `v1.4.2`. Your
code imports a package by its name: `import shared.money`.

`routine.mod` lists the packages; `routine.lock` records the exact commit and a
hash of the files of each, so everyone builds the same code. Commit both.

A package gets no permissions unless you grant them in `routine.mod`:

```
need github.com/acme/shared   v1.4.2
need gitlab.com/team/json-x   v0.3.0  as jsonx  uses net("api.team.io:443")
```

If an update to `shared` starts using the network, the build stops and names the
routine. Nothing in a package runs while it's downloaded. Private repos work with
your usual git login.

Packages are kept in `~/.cache/routine`, once for all your projects. Builds read
them from there and don't go online unless a package is missing. See
[section 2a of the spec](SPEC.md#2a-packages) for all the rules.

## Editors

Colors, errors as you type, hover and completion for Neovim, VS Code and any
other LSP editor, and compiler feedback for OpenCode's agent: see [editors/README.md](editors/README.md).

## Settings

| Variable | Effect |
|---|---|
| `ROUTINE_CC=clang` | The C compiler to use (default `cc`) |
| `ROUTINE_CACHE=dir` | Where packages are kept (default `~/.cache/routine`) |
| `ROUTINE_THREADS=N` | Threads to use (default: one per core) |
| `ROUTINE_DEBUG=1` | Report every subroutine as it ends |
| `ROUTINE_PROFILE=file` | Write per-routine time and memory to `file` at exit |
| `ROUTINE_LOOP_MEMORY=N` | Bytes a loop may use before tidying up (default 262144) |
| `kill -USR1 <pid>` | Print the live supervision tree to stderr |

## Examples

The programs are in [examples](examples). Get a copy of this repository to run
them:

```
git clone https://github.com/tolaniverse/routine
cd routine
routine run examples/jobs.rn                    # jobs in parallel, with retry and a time limit
routine run examples/github.rn                  # calls a JSON API
routine run examples/http_server.rn             # an HTTP server with four workers
routine run examples/netcheck.rn                # checks a host step by step
routine run examples/traceroute.rn github.com   # shows the route to a host
routine run examples/interfaces.rn              # lists your network interfaces
routine run examples/uptime/main.rn             # checks several sites, in three files
```

[examples/scheduler](examples/scheduler) is a larger one: it runs containers on
several servers and replaces them when a server goes quiet.
[examples/tinyurl](examples/tinyurl/REPORT.md) is a link shortener on Postgres,
with load test results.
[examples/1brc](examples/1brc) is the one billion row challenge.

## Status

Early. The language can still change in ways that break programs. The table shows
what works; [tests/README.md](tests/README.md) explains the tests.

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
| 22 | Traces: the calls that led to an error or a crash | Done (12 tests) |
| 23 | `io.in`: reading stdin | Done (3 tests) |
| 24 | Interfaces, and routines that share a name | Done (11 tests) |
| 25 | Packages: `routine init`, `add`, `remove`, `update`, `fetch`; routine.lock; grants | Done (10 tests, and 7 for fetching) |
| 26 | A waiting subroutine gives up its thread; idle threads take work from busy ones | Done (7 tests) |
| 27 | `start`: run a routine as a subroutine and go on | Done (8 tests) |
| 28 | `fs.size` and `fs.read_at`: read part of a file | Done (4 tests) |
| 29 | Maps change in place when nobody else sees them; `update` | Done (4 tests) |

## Working on the compiler

Needs Rust (1.88+) and a C compiler. In your copy of this repository,
`cargo run --` takes the place of the installed `routine` command:

```
cargo build
cargo run -- test           # run the language tests
cargo run -- run hello.rn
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
