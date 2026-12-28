# Routine language spec

How the language works. Source files end in `.rn`.

## Goals

1. **Compiled and memory-efficient.** No garbage collector. Memory is owned by
   routines and freed in bulk.
2. **Built for background and batch work.** Concurrency, supervision and
   backpressure are part of the language, not a library.
3. **You can see what runs.** Every running routine has a parent, and a running
   program can print the whole tree.
4. **Easy to write.** Few keywords, one way to do each thing.

## Decisions

| # | Decision | Rule |
|---|---|---|
| 1 | Routines | `rn` is the only way to define code. A plain call runs inline. `spawn` runs it as an isolated **subroutine**. |
| 2 | Results | A `spawn { }` block runs its lines in parallel. The closing brace waits for all of them. There is no `await`. |
| 3 | Lifetime | Supervised tree. Every subroutine has exactly one parent and cannot outlive it. There is no `detached`. Long-lived work is started high in the tree and fed through inboxes. |
| 4 | Errors | Errors are values. `catch` handles them, `?` passes them up, and ignoring one is a compile error. Crashes are separate and handled by the supervisor. |
| 5 | Memory | Routines never share writable memory. Data passed to another routine is read-only or copied. |
| 6 | Syntax | One separator (`.`), types before names (`[mut] [type] name = value`), `#` comments, `##` docs. |
| 7 | Variables | Immutable by default. `mut` marks a variable that can change. Unused variables are errors. |
| 8 | Overflow | Plain integer math crashes on overflow. `checked(...)` turns it into an error value. `wrap(...)` wraps on purpose. Same in debug and release. |
| 9 | Waiting | `spawn { }` waits for all, `spawn first { }` waits for the fastest subroutine, `first { }` waits for the first ready inbox or timer. |
| 10 | Types | Small set: numbers, `bool`, `str`, lists, maps, structs, unions. `\|` means "one of these" for errors, optional values (`\| none`) and enums. No null, no classes. |
| 11 | Capabilities | Routines declare what they can touch with `uses` (`fs`, `net`, `proc`, `env`). Calls may narrow capabilities but never widen them. No `uses` means pure. |
| 12 | Toolchain | Compiler in Rust, emitting C. Runtime in C. Binaries built with clang (or `zig cc` for cross-compiling). |
| 13 | Inline routines | `rn(i64 n) -> n * 2` makes an inline routine. Routines are values with types like `rn(i64) <- i64`. Closures copy what they capture; capturing `mut` is an error. |

## 1. Lexical rules

- `#` starts a comment that runs to the end of the line.
- `##` starts a doc comment, which attaches to the next item.
- Semicolons are optional. A newline ends a statement.
- Strings interpolate `$name` and `${expr}`.
- `.` is the only path separator: `std.io`, `io.out`, `conn.send`.

Keywords: `mod`, `import`, `pub`, `interface`, `rn`, `spawn`, `restart`, `return`, `catch`,
`if`, `else`, `for`, `in`, `break`, `continue`, `inbox`, `mut`, `first`, `type`,
`match`, `with`, `none`, `uses`, `and`, `or`, `not`, `true`, `false`.

Built-in routines: `checked`, `wrap`, `len`, `error`, `sleep`, `after`.

## 2. Modules

```
mod main

import std.io
import shop.cart

rn main {
    pen = cart.Item(name: "pen", price: 250)
    io.out("${cart.total([pen])}")
}
```

**Files and folders**

- A module is a name. Files in the same folder that start with the same `mod`
  line are one module and see all of each other's names.
- `import shop.cart` is the file `shop/cart.rn`, or the folder `shop/cart/` with
  every file in it that starts with `mod cart`. Having both is an error, and so
  is `mod cart` in several files that aren't in a folder `cart/`. Paths start
  from the main file's folder, in every file. A project file is only needed
  to use packages (section 2a).
- Letter case must match exactly, on every system.
- The main file can be split too: files next to it that say the same `mod` and
  have no `rn main` of their own belong to the program. So one folder can hold
  several programs, which share the files that have no `rn main`. A file without
  a `mod` line stands alone.
- Modules may import each other.
- Each file needs its own imports.
- Files are UTF-8. A byte-order mark at the start is ignored.
- Code can be nested 100 levels deep, and one expression or
  `else if` can chain 1000 steps.

**Names**

- An imported module is used by its last segment: `cart.total(items)`,
  `cart.Item(name: "pen")`, and `cart.Item` as a type. Two imports in one file
  can't have the same last segment, and a module can't be named like a standard
  one (`net`, `io`...) at the top level.
- `pub rn`, `pub type` and `pub interface` can be used by other modules; everything else is
  private to its module. A `pub` type's fields and cases are public.
- A `pub` routine or type can't mention a private type of its module.
- `x.f(y)` finds `f` in this module first, then in the module `x`'s type comes
  from. So `item.label()` works without writing `cart.label(item)`.
- A union's cases are written `cart.Open` as values, but without the module in
  `match` arms: `Open -> ...`.

**Capabilities** work across modules as they do within one: calling a routine
needs what its `uses` line says.

**Errors and crashes** name the file when it isn't the main one:
`crash: overflow (shop/cart.rn line 47)`. `routine check` also accepts a file
that belongs to a module, and then checks that module on its own.

## 2a. Packages

```
# routine.mod
package github.com/acme/billing

need github.com/acme/shared            v1.4.2
need gitlab.com/team/json-x            v0.3.0  as jsonx  uses net("api.team.io:443")
need github.com/acme/platform/queue    v2.1.0
need github.com/acme/tools             ../tools
```

```
import shared.money     # money.rn in github.com/acme/shared
import jsonx
import queue
```

**Projects**

- `routine.mod` makes its folder a project. A program belongs to the nearest
  `routine.mod` in its folder or a folder above it. Without one, nothing
  changes: there are no packages, and imports work as in section 2.
- `routine init` writes `routine.mod`, `main.rn`, `tests/` and `.gitignore`. The
  `package` line is taken from the git remote when there is one.
- `package <path>` names this project, so other projects can need it.
- `need <path> <version>` adds a package. `<version>` is a tag such as
  `v1.4.2`, a full 40-character commit hash, or a folder (starting with `.` or
  `/`) to use as it is, for working on two projects at once. Then come
  `as <name>` and `uses ...`, both optional, in that order.
- A path is `host/owner/repo`, optionally followed by a folder inside the repo:
  `github.com/acme/platform/queue` is the folder `queue/` of
  `github.com/acme/platform`. Any host reachable with git over https works:
  `github.com`, `gitlab.com`, `bitbucket.org`, and self-hosted servers.
- `#` starts a comment. Each `need` path appears once.

**Names**

- A package is imported by its name: the last part of its path, or the name
  after `as`. Names must be valid identifiers (`json-x` needs `as`), must
  differ from each other, from standard modules and from folders next to the
  main file.
- `import shared` is the module in the package's own folder: the files there
  with a `mod` line, which must all say the same name. `import shared.money` is
  `money.rn` or `money/` in that folder. Only `pub` names can be used, as with
  any module.
- Inside a package, imports start from the package's folder, and its own
  packages come from its own `routine.mod`. Files with `rn main` in a package
  are its programs, not part of what others import. Folders named `tests` are
  not included.

**Versions**

- A version is a git tag `vMAJOR.MINOR.PATCH`. For a package in a folder of a
  repo, the tag starts with the folder: `queue/v2.1.0`.
- Every package is built once, at one version. When several packages need the
  same one, the highest version that any of them asks for is used (the
  lowest that satisfies all). Only the versions that end up in the build
  count: what an older version needed is forgotten. Versions with different MAJOR numbers can't be
  mixed: that is an error naming both packages that need it. Below `v1`, the
  MINOR number counts as MAJOR: `v0.3.x` and `v0.4.x` can't be mixed.
- `routine.lock` records, for each package, the version, the commit, and a
  SHA-256 hash of its files. It is written by `routine add`, `remove`, `update`
  and `fetch`, and by nothing else. Commit it.

**Security**

- A package may use only what its `need` line grants with `uses`, in the same
  terms as section 8b. No `uses` means none: the package's routines must all be
  pure, or only print. A routine in a package that declares more than its
  grant is an error at that routine, naming the `need` line to change.
- A package's own `need` lines can grant its packages no more than it was
  granted itself, so grants only come from the project down. A package can't
  need itself. A package needed by several others gets what they grant it
  together.
- Every download is checked against the hash in `routine.lock`. A different
  hash (a moved tag, changed files) stops the command and names the package.
- Nothing in a package runs while it is fetched or built. Only `.rn` files,
  `routine.mod`, and files whose names start with `LICENSE`, `COPYING` or
  `README` are kept. A package with a file name that could point outside its
  folder (`..`, `.git`), a file over 8 MB, or over 64 MB in all is refused.
- Packages are fetched with `git`, so private repos use your existing git
  login (SSH keys, credential helpers). To use SSH instead of https, use git's
  `url.<base>.insteadOf` setting. Routine stores no passwords or tokens.

**Fetching and the cache**

- `run`, `build`, `check`, `test` and the language server read packages from
  the cache and never change `routine.lock`. A package missing from the cache is
  downloaded at the commit in the lock. If `routine.mod` and `routine.lock`
  disagree, they stop and say to run `routine fetch`.
- The cache is shared by every project: `$ROUTINE_CACHE`, else
  `$XDG_CACHE_HOME/routine`, else `~/.cache/routine`. Each package is stored
  once per commit, read-only, and checked when stored. `routine add`,
  `remove`, `update` and `fetch` check the stored files again, and fetch a
  copy that was changed again.
- Downloads run in parallel, one shallow fetch of one commit each, without
  history.

| Command | Does |
|---|---|
| `routine init [path]` | Starts a project |
| `routine add <path>[@version]` | Adds a package, or changes its version. Without a version, the newest tag |
| `routine remove <name>` | Removes a package |
| `routine update [name]` | Moves packages to their newest version with the same MAJOR |
| `routine fetch [--locked]` | Brings `routine.lock` in line with `routine.mod` and downloads what is missing. With `--locked`, fails instead of changing the lock (for CI) |

## 3. Routines

```
rn name(type param, type a, type b) <- return_type {
    ...
}
```

- `<- void` may be omitted.
- Each parameter names its own type, type first: `i8 x, i8 y`.
- Declarations follow `[mut] [type] name = value`. Both `mut` and the type
  are optional; without a type it is inferred:
  `name = "tolani"`, `i8 answer = ...`, `mut total = 0`, `mut u32 h = 0`.
- Variables are **immutable by default**:
  1. `x = 1` declares `x`, and it cannot be changed.
  2. `mut x = 1` declares a changeable `x`. After that, `x = 2` changes it.
  3. Declaring the same name twice in one scope is a compile error.
  4. A variable that is declared but never used is a compile error.
- Parameters are immutable.
- Calling a routine directly (`f(x)`) runs it inline, in the caller's memory.
  Plain recursion is an ordinary call.

### Details

1. Whole-number literals with no type default to `i64`.
2. No shadowing: a name already visible (outer block or parameter) cannot be
   declared again. Sibling blocks may reuse a name.
3. A `mut` variable that is never changed is a compile error.
4. No automatic number conversions: `i8 + i32` is an error; write `i32(a) + b`.
   A conversion that doesn't fit crashes with `overflow`.
5. A literal that doesn't fit its type is a compile error: `i8 a = 300`.
6. Integer division truncates toward zero: `-7 / 2` is `-3`, `-7 % 3` is `-1`.
7. `**` binds tighter than `*` and unary `-`, and is right-associative:
   `2 ** 3 ** 2` is `512`, `-2 ** 2` is `-4`.
8. Logic uses words: `and`, `or`, `not`.
9. `if` only accepts `bool`.
10. `a..b` includes `a` and excludes `b`.
11. `io.out` and `io.err` take a `str` and add a newline.
12. String escapes: `\n`, `\t`, `\r`, `\0`, `\"`, `\\`, `\$`.
13. A routine with no parameters may omit `()` in its definition; calls always
    use `()`.
14. Parameters are exempt from the unused-variable rule. Names starting with
    `_` are exempt too.

## 3a. Inline routines and closures

```
doubled = nums.map(rn(n) -> n * 2)              # one expression, types inferred
scale   = rn(i64 n) -> n * factor               # closure: copies factor
check   = rn(str s) <- bool {                   # block form
    return len(s.trim()) > 0
}

rn apply(rn(i64) <- i64 f, i64 x) <- i64 {      # routine type as a parameter
    return f(x)
}
```

| Thing | Syntax |
|---|---|
| Routine type | `rn(i64) <- i64` |
| Inline, one expression | `rn(i64 n) -> expr` |
| Inline, block | `rn(i64 n) <- i64 { ... }` |

- `<-` always introduces a **type**; `->` always means "produces this".
- Parameter types may be left out when the context fixes them.
- A closure **copies** captured values when it is created. Capturing a `mut`
  variable is a compile error.
- Closures are ordinary immutable values: they can be passed to `spawn` and
  sent through inboxes.
- A routine type carries capabilities: `rn() <- []u8 | error uses net`. A
  routine type without `uses` accepts only pure routines.
- No `inline` keyword: the compiler inlines small routines itself.

## 4. Subroutines and `spawn` blocks

```
spawn {
    a = sum(xs[..half])
    b = sum(xs[half..])
} catch (e) {
    io.err(e)
}
# a and b are available here
```

- Each line in a `spawn` block runs as an isolated subroutine with its own memory.
- The closing brace waits for every subroutine in the block.
- Variables assigned in the block can be read after the block.
- Spawned recursion is allowed. Code should switch to plain loops below a
  size cutoff, because a spawn costs much more than a call.
- There is no limit on waiting subroutines. They take no memory of their own
  until they run, and a parent that waits runs its own children first.

### Details

1. Each line is `name = call`, `type name = call`, or a bare `call`, where the
   call is a routine, a routine value, or a method-style routine call.
2. Results are visible only after the block; lines can't use each other's
   results. Results can't be `mut`.
3. All arguments are evaluated in the parent, in order, before any
   subroutine starts.
4. If any line can return an error, the block needs `catch`. The error seen
   is the first failure in line order.
5. A crash inside a subroutine stays inside it. With `catch`, it arrives as
   an error whose text is `crash: <kind> (line N)`. Without `catch`, the
   parent crashes the same way (the failure goes up the tree).
6. When the block has result variables, its `catch` block must end with
   `return`.
7. Results are deep-copied into the parent's memory at the closing brace;
   then each subroutine's memory is freed.
8. Plain calls share the caller's memory. Memory of `main` (and of anything
   it calls directly) lives until the program ends.
9. `ROUTINE_THREADS=N` sets the number of threads; the default is one per core.
10. A subroutine that waits (an inbox, a socket, `sleep`, the end of a `spawn`
    block) gives up its thread meanwhile, keeping only the stack it was using
    (usually under 2 KB). It goes on on the thread where it started waiting.
    A loop gives up its thread now and then if others there are ready, so a
    long computation delays them by about 10 ms at most.

### `start`

```
rn accept_all(net.Listener l) <- void | error {
    for {
        c = l.accept()?
        start serve(c)
    }
}
```

- `start f(x)` runs `f(x)` as a subroutine and goes on at once. A routine
  value or a method call works too: `start c.serve()`.
- **The subroutine belongs to the routine that started it.** That routine waits
  for everything it started before it returns. If it is stopped or crashes,
  what it started is stopped too. So nothing outlives the routine that started
  it, and `kill -USR1` shows started subroutines under it.
- Nobody sees the result, so the routine can't return an error: it handles its
  own. A crash is printed to stderr with its trace (`crash in serve, run with
  start: ...`) and doesn't stop the routine that started it.
- `start restart(on-error) f(x)` restarts it as in `spawn` (section 5).
- The arguments are copied, since the routine that started it goes on and may
  free its memory. A socket passed to it moves to it.
- Its capabilities must fit inside those of the routine that starts it.
- A routine that starts many over time (a server) doesn't keep their memory:
  finished ones are freed as it starts more.
- `start` can't be used in an inline routine yet.
- `start` is still a name too: `start = 5` and a parameter called `start` work.

## 5. Supervision

```
spawn restart(on-error, backoff: 1s..30s) {
    worker(jobs)
    server(":8080", jobs)
}
```

- A parent supervises the subroutines it spawns.
- Restart policies: `never` (default), `on-error`, `always`.
- Options: `backoff: 1s..30s` (waits double after each failure, up to the
  maximum) and `max: n` (restarts after failures; default 5).
- `on-error` restarts after a crash or a returned error. `always` also
  restarts after a normal return, without counting toward `max`.
- When restarts go past `max`, the block fails with the last failure (to its
  `catch`, or up the tree). The runtime supervises the top routine.
- Each restart is reported on stderr: `restart: crash: <kind> (line N), restart 1 of 5`.
- A restarted subroutine gets fresh memory and the same arguments.
- When a parent stops, its whole subtree is stopped at once.
- `spawn first` can't be combined with `restart`.
- `kill -USR1 <pid>` makes a running program print its live supervision
  tree to stderr: every running routine, nested under its parent, with its
  memory, time since it first started, and restarts. `ROUTINE_DEBUG=1`
  reports every subroutine as it ends.

### Stopping (cancellation)

A stopped subroutine (a `spawn first` loser, or the subtree of one) unwinds at
its next stop point: any wait (`recv`, `send` on a full inbox, `first`,
`sleep`, the end of a `spawn` block) or a loop pass (checked every 1024
passes). Straight-line code between stop points runs to the next one.

## 6. Inboxes

```
jobs = inbox[Job](size: 1000)

jobs.send(Job(body))      # waits if the inbox is full
jobs.close()              # no more sends

for job in jobs {         # waits for each message; ends when closed and empty
    process(job)
}

match jobs.recv() {       # one message: Job | none
    Job j -> process(j)
    none  -> io.out("closed")
}
```

- An inbox is a bounded, typed queue between routines; a size is required.
- `send` copies the value into the inbox, so the sender can keep using its own.
- A full inbox makes `send` wait (backpressure). `send` on a closed inbox
  crashes with `send on closed inbox`.
- `recv()` returns `T | none`; `none` means closed and empty.
- Any value can be sent, including routine values (closures).
- Inbox loops and `for { }` have memory of their own. When it grows past a
  limit (256 KB, or four times what is still needed), the end of a pass moves what
  outer variables still hold to fresh memory and frees the rest. So a
  long-running loop's memory depends on the state it keeps, not on how many
  passes it has made. Sockets opened in a pass close at its end.
- `for x in list` and ranges are finite and use the routine's memory.
- Inboxes themselves are never freed yet.

## 6a. Waiting

Three blocks, chosen by the job:

| Block | Waits until | Use it for |
|---|---|---|
| `spawn { }` | **all** lines finish | Split work, then combine results |
| `spawn first { }` | **one** subroutine succeeds; the others are stopped | Mirrors, racing strategies, hedged requests |
| `first { }` | **one** inbox or timer is ready | Workers that also listen for control messages or timeouts |

```
rn worker(inbox[Job] jobs, inbox[Cmd] control) {
    for {
        first {
            job = jobs.recv() -> match job {
                Job j -> process(j)
                none  -> return
            }
            cmd = control.recv() -> return
            after(30s)           -> io.out("idle for 30s")
        }
    }
}

spawn first {
    file = fetch("https://mirror-a/f.zip")
    file = fetch("https://mirror-b/f.zip")
} catch (e) {
    io.err("every mirror failed: $e")
    return
}
# file holds the fastest successful result; the slower subroutine was stopped
```

- In `first { }`, each arm is `[name =] inbox.recv() -> action` or
  `after(duration) -> action`. A `recv` arm binds `T | none` (`none` when the
  inbox is closed and empty). At most one `after` arm.
- When several arms are ready, the first one in line order runs. Only one
  arm's action runs.
- In `spawn first { }`, every line must set the same variable (or none) with
  the same type. The first line to **succeed** wins; failures are skipped.
  When every line fails, the block fails with the first failure in line
  order.
- `for { }` with no condition loops until `return`.
- `sleep(duration)` waits; it can be stopped.

### Durations

- Literals: `100ms`, `30s`, `5m`, `1h`. The type is `duration`.
- Durations can be compared and put in strings (`"$d"` prints `90s`, `2m`, `1500ms`).
- No duration arithmetic yet.

## 6b. Types

| Kind | Example | Notes |
|---|---|---|
| Numbers | `i8 … i64`, `u8 … u64`, `f64` | See section 7a |
| Basics | `bool`, `str` | `str` is immutable UTF-8 |
| List | `[]u8`, `[]Job` | Ordered, sliceable: `xs[..half]` |
| Map | `map[str, i64]` | Key to value; see 7d |
| Inbox | `inbox[Job]` | See section 6 |
| Struct | `type Job { ... }` | Named fields, type first |
| Union | `type Cmd = Stop \| Pause(duration d)` | One of several shapes |
| Optional | `Page \| none` | There is no null |

**Structs**

```
type Job {
    str id
    []u8 body
    u8 tries = 0                               # default value
}

job = Job(id: "a1", body: data)                # named fields
retry = job with (tries: job.tries + 1)        # changed copy
```

**Unions and `match`**

```
type Cmd = Stop | Pause(duration d) | Resize(u32 workers)

match cmd {
    Stop      -> return
    Pause(d)  -> sleep(d)
    Resize(n) -> scale(n)
}
```

- `match` must cover every case, or it is a compile error.
- `|` is the one "one of these" mechanism: `T | error`, `T | none`,
  `T | error | none`, and user unions all work with `match`.
- `catch` and `?` are shorthand for matching the `error` case.

**Methods**

No classes. A routine whose first parameter is `T` can be called with a dot:

```
rn size(Job j) <- i64 { return len(j.body) }
job.size()                                     # same as size(job)
```

Routines in one module can share a name if their first parameters are of
different types: `rn size(Job j)` and `rn size(Queue q)`. A call uses the one
that fits its first argument. Types that could overlap, like `[]T` and `[]str`,
can't share a name.

**Interfaces**

An interface is a list of routines. Any type that has them fits, without saying
so anywhere:

```
interface Notifier {
    rn send(str text) <- void | error uses net
}

type Email {
    str to
}

rn send(Email e, str text) <- void | error uses net("smtp.example.com:587") {
    ...
}

rn alert(Notifier n, str text) <- void | error uses net {
    n.send("ALERT: $text")?
}

alert(Email(to: "ada@example.com"), "disk full")?
```

- A value becomes an interface where one is expected: as an argument, a field, a
  result, an item of a `[]Notifier`, or in `Notifier n = Email(to: "a")`.
- A type fits if `x.send(...)` would find a routine with the same parameters. It
  may return less (nothing, where `void | error` is asked for) and use less. The
  routine can be in the module that needs the interface or in the type's module;
  in another module it must be `pub`. Structs, unions, numbers, texts and lists
  can fit.
- **`uses` says the most a routine may use.** A type whose `send` needs more
  doesn't fit. Calling `n.send(...)` needs all of it, because the type behind `n`
  isn't known.
- The only things to do with an interface are calling its routines, with a dot,
  and passing it on. It can't be compared, printed or turned into JSON, and the
  original type can't be taken out again. If you need that, use a union.
- A `[]Email` isn't a `[]Notifier`. Build the list as one:
  `[]Notifier all = [Email(to: "a"), Log(path: "b")]`.
- An interface can't have type parameters or include another interface.
- A call takes about a nanosecond longer than a direct one.

| You have | Use |
|---|---|
| A fixed set of kinds | a union and `match` |
| The same code for any type | generics |
| Types that others add, or fakes for tests | an interface |

**Generics**

A routine or type can work with any type. Its type parameters go in square
brackets after the name:

```
type Queue[T] {
    []T items = []
}

type Result[A, B] = Won(A value) | Lost(B why)

rn put[T](Queue[T] q, T x) <- Queue[T] {
    return q with (items: q.items.push(x))
}

Queue[str] q = Queue()
full = q.put("a").put("b")
```

- **Type arguments are never written in calls.** They come from the arguments
  and from the type the result is used as. Arguments whose own type depends on
  the use (`[]`, `none`, whole numbers, closures) are looked at last, in whatever order works. If that
  isn't enough, the error asks for a type: `Queue[str] q = Queue()`.
- In types they're always written: `Queue[str]`, `shop.Page[cart.Item]`.
- **The body is checked once, where it's written**, for every possible `T`. So a
  `T` can be stored, passed on, returned, copied and sent, but not compared,
  printed, used as a map key or turned into JSON. Take a routine that does it:
  `rn join[T]([]T xs, rn(T) <- str text) <- str`. A caller never gets an error
  about the inside of a generic routine.
- A type argument can't be `void`, `error`, or have its own `| none` or
  `| error`. Put it in a type of your own.
- `x.f()` works when the first parameter says something about the type, like
  `Queue[T]` or `[]T`. A bare `T` doesn't count.
- A generic routine can be a value where the routine type is known:
  `rn(str) <- str f = id`, or `xs.map(id)`.
- Every set of type arguments gets its own compiled version, so there's no cost
  at run time. Code that would need endless versions is an error. Measurements
  count all versions of a routine as one.

**Capability parameters**

A helper often needs whatever the routine it's given needs. `uses C` in the
brackets names that:

```
rn retry[T, uses C](i64 tries, rn() <- T | error uses C f) <- T | error uses C {
    for _ in 1..tries {
        got = f() catch {
            continue
        }
        return got
    }
    return f()
}
```

- At each call, `C` is everything that the routines given for it need together,
  and the caller must have that. `retry(3, rn() -> fs.read("./a"))` needs
  `fs.read("./a")`; with a pure routine it needs nothing.
- It's never written in the call.
- Inside the helper, `C` only allows calling what came with it. Using a file or
  the network directly still needs its own entry: `uses C, fs.write("./log")`.
- A helper can have several (`[uses A, uses B]`). Only routines can have them,
  not types.
- A closure whose capabilities are worked out, and that uses a path or host only
  known at run time, is held to what the routine it's written in may use.

**Left out:** classes, inheritance, operator overloading, null.

## 7. Errors

```
rn parse_port(str s) <- u16 | error {
    n = i64(s)?
    if n > 65535 {
        return error("port out of range: $n")
    }
    return u16(n)
}

port = parse_port(arg) catch (e) {
    io.err(e)
    return
}
```

- `T | error` in a signature means the routine can fail.
- Every call that can fail must be `catch`ed or `?`ed. Otherwise it is a
  compile error.
- `?` returns the error to the caller unchanged.
- There are no exceptions and no `finally`.
- **Crashes** (bugs, out of bounds, out of memory) are not errors. The
  subroutine dies, and its supervisor applies its restart policy.

### Traces

When a program ends with an error or a crash, it also prints the calls that led
there, the innermost first:

```
$ routine run main.rn
error: cannot read missing.txt: No such file or directory
  read_config  config.rn line 5
  start        main.rn line 9
  main         main.rn line 16
```

- An error's trace is where it was made, and stays with it: through `?`, an
  inbox, or when it's kept in a variable.
- A caught error has its trace as text: `e.trace`. `"$e"` is only the message.
- Crashes caught by a `spawn` block's `catch` have one too, and restarts print
  it. `(spawn)` marks a line of a `spawn` block.
- A call that repeats itself is one line: `down  main.rn line 8 (100 times)`. A
  long trace keeps its first 20 and last 8 lines.
- Traces are always on. They cost a few percent in code that does almost nothing
  but call small routines, and nothing you'd notice elsewhere.
- `(closure)` marks a call made inside an inline routine.
- `return f(...)` inside `f` itself starts `f` over instead of calling it, and so
  does `f(...)` as the last thing in an `f` that returns nothing. It uses no
  stack, and doesn't show up in traces. Every other call uses stack until it
  returns.
- An error more than 1000 calls deep only has the innermost ones, and then
  `...`. When the stack runs out, the trace starts somewhere in the recursion,
  because the exact place isn't known.

### Details

1. `catch` has two forms. `catch (e) { ... }` runs a block; when the value
   isn't `void`, the block must end with `return` (or, in a loop, `break` or
   `continue`). When nothing uses the value, the block may simply end. `catch -> value` gives a
   replacement value. The `(e)` is optional in both.
2. `catch` removes only the error: `T | error | none` becomes `T | none`.
   `?` does the same, passing the error up.
3. A routine returning `void | error` may end without `return`.
4. `main` may return `void | error`. An error from `main` prints
   `error: <message>` and the trace to stderr and exits with code 1.
5. An `error` value can go straight into a string (`"$e"`) or `io.out`/`io.err`.
6. Fields can't be changed in place (`job.size = 2` is an error); use `with`.
7. Struct construction always names its fields. Union cases take positional
   values: `Pause(30)`.
8. A struct can't contain itself by value; a list (`[]Node`) is fine.
9. Built-ins: `len(list or str)`, `list.map(rn)`, `list.filter(rn)`,
   `error(str)`, `checked(...)`, `wrap(...)`.
10. Indexing out of range crashes with `index out of bounds`.
11. In a list literal, the first item decides the type; a leading integer
    literal means `i64` unless a later item fixes a specific integer type.

## 7a. Integer overflow

```
rn double(i8 x, i8 y) <- i8 | error {
    return checked((x ** 2) * y)?        # overflow becomes an error value
}

rn hash([]u8 data) <- u32 {
    mut u32 h = 2166136261
    for b in data {
        h = wrap((h ^ b) * 16777619)     # wrapping on purpose
    }
    return h
}
```

| Form | On overflow | Use it for |
|---|---|---|
| plain `a * b` | Crash; the supervisor applies its restart policy | Normal code, where overflow means a bug |
| `checked(expr)` | Returns an `error` value | Math on outside input: sizes, ports, offsets |
| `wrap(expr)` | Wraps around (two's complement) | Hashes, checksums, rolling counters |

- Behaviour is identical in debug and release builds.
- `checked` and `wrap` apply only to the arithmetic written directly inside the
  parentheses, not to routines called from there.
- The compiler removes overflow checks where it can prove the result fits.

## 7b. Bits, strings and slices

**Bit operators** (on integers of the same type):

| Operator | Meaning |
|---|---|
| `a & b`, `a \| b`, `a ^ b` | and, or, xor |
| `~a` | flip every bit |
| `a << n`, `a >> n` | shift; `n` may be any integer type |

- Logic stays as words (`and`, `or`, `not`), so the symbols mean bits only.
  `true & false` is an error that suggests `and`.
- Precedence, high to low: `**`, unary `-` `~`, `* / %`, `+ -`, `<< >>`,
  `&`, `^`, `|`, comparisons, `not`, `and`, `or`. So `a & mask == 0`
  compares the masked value, and `1 + 2 << 3` is `24` (as in Rust and Go).
- Shifts drop the bits that fall off; that is not overflow. A shift amount
  below 0 or at least the type's width crashes with `shift out of range`.
  `>>` on signed types keeps the sign.
- Literals: `0xFF`, `0b1010`, with `_` allowed anywhere: `1_000_000`.

**Strings** are UTF-8 bytes:

- `s[i]` is the byte at `i`, as `u8`. Out of range crashes.
- `s[a..b]`, `s[a..]`, `s[..b]`, `s[..]` are substrings by byte position.
  Bad bounds crash with `slice out of bounds`; cutting a multi-byte
  character crashes with `not a character boundary`.
- Methods: `split(str) <- []str`, `trim() <- str`, `contains(str) <- bool`,
  `starts_with(str)`, `ends_with(str)`, `find(str) <- i64 | none`.
  `split` keeps empty parts; an empty separator crashes.
- `i64("42")` (any integer type) parses text and gives `i64 | error`.
  Surrounding spaces are allowed. Errors read `not a number: "4x2"` or
  `300 does not fit in u8`.

**Lists:** `xs[a..b]` (same forms as strings) and `xs.push(x)`, which returns
a new list one item longer. `push` appends in place when the list ends where
its buffer's last append ended, and copies into a buffer twice the size
otherwise, so building a list with `push` costs O(n). Lists sharing a buffer
never see each other's items. `concat` does the same, and so does extending a
text, as in `s = "$s$more"`, so building a long text in a loop is O(n) too.

Slices share memory with what they came from; that is safe because values
can't change, and they are copied like any other value when they leave a
subroutine or a per-message scratch area.

**Stack overflow:** unbounded recursion crashes with `crash: stack overflow`,
contained inside a subroutine like any other crash. Each thread has an 8 MB
stack (`main` uses the system limit).

## 7c. Loop control and comparing unions

- `break` leaves the innermost loop; `continue` starts its next pass. Both
  work in every loop (`for x in ...`, ranges, inboxes, `for { }`) and stop
  at closure boundaries. Loop memory is handled on both.
- A `for { }` that contains a `break` no longer counts as "never ends", so a
  routine still needs a `return` after it.
- `==` and `!=` work on unions whose cases carry no fields (enum-like):
  `if e.level == Error`. Unions with fields still need `match`.
- Several union cases can share an arm: `Debug | Info -> ...` (no bindings).
- `match` works on strings and integers with literal arms; `|` joins
  alternatives, and a `_` arm is required (the set of values is open):

```
match word {
    "WARN" | "WARNING" -> return Warn
    "ERROR"            -> return Error
    _                  -> return error("unknown level $word")
}
```

- Character literals: `'a'` is the byte value 97 (an integer literal), so
  `s[i] == 'a'` and `match s[i] { 'a' | 'e' -> ... }` work. Escapes: `\n`,
  `\t`, `\r`, `\0`, `\\`, `\'`. Characters outside ASCII are an error (they
  are more than one byte; use a string).


## 7d. Decimals and maps

**`f64`** is the one decimal type.

- Literals: `1.5`, `2.5e-3`, `1_000.25`. A whole-number literal becomes `f64`
  where one is expected: `f64 x = 2`, `x / 3`. Variables never convert by
  themselves: write `f64(n)` or `i64(x)`.
- **An `f64` is always a finite number.** Division by zero crashes with
  `division by zero`, a result that is too large with `overflow`, and a
  meaningless one (`(-1.0) ** 0.5`) with `the result is not a number`.
  `checked(...)` turns these into errors. `wrap(...)` is for integers only.
- `i64(x)` drops the decimals, and crashes with `overflow` if it doesn't fit.
  `f64("1.5")` parses text and gives `f64 | error`.
- Methods: `round()`, `floor()`, `ceil()`, `abs()`, `sqrt()` give `f64`;
  `fixed(2)` gives text with that many decimals.
- In a string, an `f64` is the shortest text that reads back as the same
  number, always with a decimal point or exponent: `2.0`, `0.1`, `1e16`.
- As everywhere, decimals are binary: `0.1 + 0.2` is `0.30000000000000004`.
  Keep money in whole cents.

**`map[K, V]`**: keys are `str` or any integer type.

```
ages = map[str, i64]("ada": 36, "bob": 41)
more = ages.set("cy", 7)          # ages itself doesn't change
match more.get("ada") {
    i64 a -> io.out("$a")
    none  -> io.out("unknown")
}
for name, age in more { io.out("$name $age") }
```

| | |
|---|---|
| `get(k)` | `V \| none` |
| `get_or(k, v)` | `V` |
| `has(k)` | `bool` |
| `set(k, v)`, `remove(k)` | a new map |
| `update(k, v, join)` | a new map: with `v` if `k` is new, else with `join(old, v)` |
| `keys()`, `values()` | lists |
| `len(m)` | how many keys |

- `update` is for counting and collecting:
  `counts = counts.update(word, 1, rn(a, b) -> a + b)`.
- Maps are values, like lists. Versions share memory, so `set` takes about
  constant time when it extends the newest version, and copies otherwise.
- `m = m.set(k, v)` and `m = m.update(...)` on a `mut` variable overwrite the old
  value when no other map can see it, so a counting loop's map stays the size of
  its keys. Using `m` as a value (`x = m`, `f(m)`, `for k, v in m`) shares what
  it holds then, and the next change of each key takes new memory once.
- The order is the order in which keys were last set.
- Values can't be `| none` or `| error`; leave the key out instead.
- In JSON, a map with `str` keys is an object, and `f64` is any number.

## 8. Memory

- Each routine owns a memory region, which is freed all at once when it ends.
- Files and sockets are closed when the routine that owns them ends.
- Data crossing a routine boundary:

| Where the data goes | What happens |
|---|---|
| Into a `spawn` block | Lent read-only (no copy) |
| Through an inbox | Copied |
| Result back to the parent | Copied into the parent |
| Small values | Always copied |

- No two routines can write the same memory, so there are no data races and no locks.
- Inbox loops and `for { }` tidy up after themselves (see section 6), so a
  long-running loop's memory doesn't grow with the number of passes.

## 8a. Shared data

Routines can't write to the same memory. There are two ways to share data:

- **Data that doesn't change** (settings, lookup tables): create it in a parent
  and pass it to the routines it spawns. They read it without copying.
- **Data that changes** (caches, counters, rate limits): let one routine own it.
  The others send it requests through an inbox and get copies back. All requests
  go through that one routine, so it can become the slowest part.

A built-in `store[K, V]` for the second case is planned, but doesn't exist yet.

## 8b. Capabilities

```
rn resize_images([]str paths) <- void | error
    uses fs.read("./photos"), fs.write("./thumbs")
{
    ...
}

rn fetch(str host) <- str | error uses net("*.example.com:443") {
    return net.fetch("https://$host/")
}
```

| Capability | Grants | Pattern |
|---|---|---|
| `fs.read(path)` / `fs.write(path)` | Files at or under a path | A path; `..` can't escape it |
| `fs(path)` | Both of the above | |
| `net(host:port)` | Connections to matching hosts | `*.example.com:443`, `localhost`, `*` |
| `net.listen(ip:port)` | Accepting connections and packets on a local address. Not included in `net` | `127.0.0.1:8080`, `0.0.0.0`, `*` |
| `proc(cmd)` | Running a command | The command name, exactly |
| `env(name)` | Reading an environment variable | The variable name, exactly |
| `all` | Everything | (the default for `main`) |

Leaving out the pattern (`fs.read`, `net`, `proc`, `env`) means any path,
host, command or variable.

1. A routine may only use what its `uses` line lists. `io.out`/`io.err` and
   `sleep` need no capability.
2. A routine may only call or spawn routines whose capabilities fit inside its
   own. Capabilities narrow down the tree, never widen.
3. A routine with no `uses` line is pure. Default values of struct fields
   must be pure too, since they run wherever the struct is built.
4. `main` defaults to `uses all`. With an explicit `uses`, `main` is limited too.
5. When the path/host/command is written literally, the compiler checks it.
   When it is computed, the compiler checks that some capability of that kind
   is declared, and the runtime checks the actual value against the patterns.
   A runtime violation crashes with `capability denied: <cap> <value>`; inside
   a subroutine that crash is contained like any other.
6. Path checks follow symlinks and `..` the way the system does, also through
   links to files that don't exist yet, and the file that is opened is the one
   that was checked. So a link inside an allowed folder can't reach outside
   it. (A link swapped in between the check and the open is not caught.)
7. **Routine types carry capabilities:** `rn() <- str uses net`. A routine
   type without `uses` is pure, so a pure parameter, list or inbox only
   accepts pure routine values. A value with fewer capabilities fits a type
   with more. Calling a routine value needs its capabilities.
8. A closure written where a routine type is expected may use only what that
   type allows. Otherwise its capabilities are worked out from its body
   (`fs.read` with a computed path counts as `fs.read` on any path).
9. Write `(rn() <- str uses net)` in parentheses when a routine returns a
   routine type and also has its own `uses` line.

## 8c. Standard library

| Module | Routine | Capability |
|---|---|---|
| `std.io` | `out(str)`, `err(str)` | none |
| | `in() <- str \| none` (one line from stdin) | none |
| `std.fs` | `read(str path) <- str \| error` | `fs.read` |
| | `size(str path) <- i64 \| error` (in bytes) | `fs.read` |
| | `read_at(str path, i64 start, i64 size) <- []u8 \| error` | `fs.read` |
| | `write(str path, str data) <- void \| error` | `fs.write` |
| | `exists(str path) <- bool` | `fs.read` |
| | `list(str dir) <- []str \| error` (sorted names) | `fs.read` |
| | `remove(str path) <- void \| error` | `fs.write` |
| `std.net` | see section 8d | `net`, `net.listen` |
| `std.json` | see section 8e | none |
| `std.proc` | `run(str cmd, []str args) <- str \| error` (stdout) | `proc` |
| `std.env` | `get(str name) <- str \| none` | `env` |
| | `args() <- []str` | none |

| `std.list` | helpers for lists, below | whatever the routines given need |
| `std.jobs` | running work, below | whatever the routines given need |

- `fs.read_at` reads part of a file, so a file can be larger than memory, and
  subroutines can each read their own part. It gives up to `size` bytes from
  byte `start`: fewer when the file ends first, none from the end on. A
  negative `start` or `size` crashes. It gives bytes because a part can begin
  or end inside a character; `.text()` turns bytes into text without copying.
- `fs.size` and `fs.read_at` are for ordinary files. A folder, a pipe or a
  device is an error.
- `io.in()` waits for a line and gives it without its line end. `none` means the
  input has ended. Routines that read at the same time each get whole lines.

```
for {
    match io.in() {
        str line -> io.out("you wrote: $line")
        none     -> break
    }
}
```

- `proc.run` returns stdout. A non-zero exit becomes an error; stderr passes
  through.

**`std.list`** and **`std.jobs`** are written in Routine and come with the
compiler: `src/std/list.rn`, `src/std/jobs.rn`. With `import std.list`, lists
also have them as methods: `xs.sort_by(rn(x) -> x.size)`.

| `list.` | Result |
|---|---|
| `first_of(xs)`, `last_of(xs)` | `T \| none` |
| `find(xs, want)`, `position(xs, want)` | the first that fits, or its place; `\| none` |
| `count(xs, want)`, `any(xs, want)`, `all(xs, want)` | `i64`, `bool`, `bool` |
| `fold(xs, start, step)` | `A`, where `step` is `rn(A, T) <- A` |
| `reverse(xs)`, `flatten(lists)`, `batches(xs, size)` | `[]T`, `[]T`, `[][]T` |
| `join(texts, between)` | `str` |
| `group_by(xs, key)` | `map[str, []T]`, keys in order of first appearance |
| `unique_by(xs, key)` | `[]T`, the first for every key |
| `sort_by(xs, key)`, `sort_by_text(xs, key)` | `[]T`, by an `i64` or a `str` |
| `sort_with(xs, before)` | `[]T`, where `before(a, b)` says if `a` goes first |

Sorting keeps the order of equal items.

| `jobs.` | What it does |
|---|---|
| `retry(tries, wait, f)` | runs `f` until it succeeds; gives the last error |
| `par_map(xs, f)` | `f` on every item at the same time, results in order |
| `par_map_max(xs, most, f)` | the same, at most `most` at a time |
| `try_par_map(xs, f)` | for an `f` that can fail; the first failure stops the rest |
| `within(limit, f)` | stops `f` with an error if it takes longer than `limit` |
| `fastest(a, b)` | runs both; the first success wins and the other is stopped |

## 8d. `std.net`

Four layers; use whichever fits. Everything that can fail returns an error,
every wait takes a timeout, and a stopped routine leaves any wait within
about 100 ms (about a second inside curl, see TLS below).

**Names**

| Routine | Result |
|---|---|
| `net.lookup(str host)` | `[]str \| error`: its addresses |
| `net.reverse(str ip)` | `str \| error`: its name |

Both need `net` for that host, on any port. The system resolver decides how
long a lookup may take, and it can't be stopped half-way.

**Sockets.** Three types: `net.Conn`, `net.Listener`, `net.Udp`.

| Routine | Result | Capability |
|---|---|---|
| `net.dial(str host, i64 port, duration timeout)` | `net.Conn \| error` | `net` |
| `net.dial_tls(...)`, same arguments | `net.Conn \| error`, encrypted, certificate checked | `net` |
| `net.dial_udp(...)`, same arguments | `net.Conn \| error`, one read or write per packet | `net` |
| `net.listen(str ip, i64 port)` | `net.Listener \| error` | `net.listen` |
| `net.listen_udp(str ip, i64 port)` | `net.Udp \| error` | `net.listen` |

Port 0 picks a free port; `l.local()` tells which.

| On a `net.Conn` | |
|---|---|
| `read(i64 max, duration)` | `[]u8 \| error \| none`: what has arrived, up to `max`; `none` at the end |
| `read_exact(i64 n, duration)` | `[]u8 \| error`: exactly `n` bytes |
| `read_until(str sep, i64 max, duration)` | `[]u8 \| error \| none`: up to and including `sep` |
| `write([]u8, duration)` | `void \| error`: all of it |
| `finish()` | `void \| error`: done writing, still reading (not for TLS) |
| `peer()`, `local()` | `net.Addr \| error`, with `ip` and `port` |
| `nodelay(bool)`, `keepalive(bool)`, `ttl(i64)` | `void \| error` |
| `close()` | Closing twice is fine |

| On the others | |
|---|---|
| `Listener`: `accept()` | `net.Conn \| error`; several routines may accept on one listener |
| `Udp`: `send(str host, i64 port, []u8)` | `void \| error`; needs `net` for the target |
| `Udp`: `recv(i64 max, duration)` | `net.Packet \| error`, with `from` and `data` |
| `Udp`: `broadcast(bool)`, `ttl(i64)` | `void \| error` |
| Both: `local()`, `close()` | |

- **A socket closes when the routine that owns it ends or crashes**, or, inside
  an inbox loop, at the end of the pass. Sending it through an inbox,
  returning it, or assigning it to an outer variable moves ownership along.
  Passing it to a `spawn` line only lends it.
- Using a closed socket is an error, never a crash and never another socket.
- One routine reads and one writes a connection at a time; a second gets an error.
- Holding a `net.Conn` is permission to use it: reading and writing need no
  capability, so a routine without `uses` can serve a connection it was given.
- A TLS server (accepting encrypted connections) is not supported yet.

**Probes and interfaces**

| Routine | Result |
|---|---|
| `net.ping(str host, duration timeout)` | `net.Reply \| error`; no answer is an error |
| `net.probe(str host, i64 ttl, i64 size, duration timeout)` | `net.Reply \| error \| none`; no answer is `none` |
| `net.interfaces()` | `[]net.Interface \| error` |

- A probe is one ICMP echo packet with `size` bytes of data that may pass `ttl`
  routers. `net.Reply` has `ip` (who answered), `reached` (false when a router
  on the way answered because the hops ran out), `ttl` (of the answer, 0 if
  unknown) and `time`. Sending probes with `ttl` 1, 2, 3... gives a traceroute:
  see `examples/traceroute.rn`.
- "Unreachable" answers are errors that name who said so.
- `ping` and `probe` need `net` for the host, on any port. macOS lets every user
  send them. Linux systems differ; where it's forbidden, the error says so, and
  `sysctl net.ipv4.ping_group_range="0 2147483647"` (as root) allows it.
- `net.Interface` has `name`, `up`, `loopback`, `mtu`, `mac` (empty when there is
  none, and on macOS, which hides it) and `addrs`, each with `ip` and `prefix`
  (`24` for a `/24`). It needs some `net` capability.

**HTTP**

```
r = net.request(net.Request(
    url: "https://api.example.com/items",
    method: "POST",
    headers: [net.Header(name: "Content-Type", value: "application/json")],
    body: text.bytes(),
))?
if r.status == 201 { ... }
```

| `net.Request` field | Default | |
|---|---|---|
| `url` | | `http://` or `https://` |
| `method` | `"GET"` | |
| `headers` | `[]` | `net.Header(name:, value:)`; line breaks are refused |
| `body` | `[]` | bytes |
| `timeout` | `30s` | for everything, redirects included |
| `connect_timeout` | `10s` | |
| `max_bytes` | 16 MB | a larger response is an error |
| `max_redirects` | `0` | 0 returns the 3xx answer itself |
| `insecure` | `false` | skip certificate checks |

`net.Response` has `status`, `version`, `headers`, `body`, `url` (the final
one), `remote` (`net.Addr`) and `timing`. `r.headers.get("name")` ignores case
and gives `str | none`. `timing` has the length of each phase (`dns`,
`connect`, `tls`) and two times since the start (`first_byte`, `total`), for
the last hop.

- Any answer is a value, whatever its status. Errors are for no answer.
- Every redirect needs the capability for its host; without it the request is
  an error. `Authorization`, `Cookie` and `Host` headers are dropped when a
  redirect leads to another scheme, host or port.
- `net.fetch(str url) <- str | error` is the short form: a GET that follows no
  redirects and turns any status outside 200-299 into an error.
- `net.get(host, port, path)` is plain HTTP/1.0 with no dependencies.
- Proxy settings are ignored, because a proxy is a host that wasn't checked.
  URLs with a user name, an IPv6 address or spaces are rejected.

**TLS and HTTP use the system's `libcurl`**, loaded on first use. Without it
(some minimal Linux images) they return an error saying so; the rest of
`std.net` doesn't need it.

**Bytes and durations:** `s.bytes() <- []u8`, `b.text() <- str | error` (must be
valid UTF-8), `b.hex() <- str`, `xs.concat(ys)` for any list, and
`d.ms()`, `d.us()` `<- i64`.

## 8e. `std.json`

```
type Role = Admin as "admin" | Member as "member"

type User {
    u64 id
    Role role as "type"          # the name in JSON, when it differs
    []str tags = []              # used when the field is missing
    str | none boss              # missing or null gives none
}

u = json.parse[User](text)?      # User | error
text = json.text(u)              # str
```

| Routine type | JSON |
|---|---|
| integers | a whole number that fits; `1.5` and `1e3` are errors |
| `f64` | any number that fits |
| `map[str, T]` | an object |
| `bool`, `str` | the same |
| `[]T` | a list |
| struct | an object |
| union whose cases carry no values | a string: the case name, or its `as` name |
| `T \| none` | the value, or `null` |
| `json.Raw` | any value, kept as text in `.text`, to read later |

- Reading into a type that can't be JSON (`duration`, sockets, routines,
  unions with values) is a compile error.
- A missing field is an error unless it has a default or is `| none`. Unknown
  fields are ignored. A known field given twice is an error.
- Errors say where: `items[2].price: expected i64, found a string (line 1, column 47)`.
- The reader is strict (no comments, trailing commas or `NaN`) and allows 256
  levels of nesting.
- `json.text` writes compact JSON with fields in declaration order. `none` is
  written as `null`. A `json.Raw` that doesn't hold valid JSON crashes, so it
  can't be used to inject fields.
- No capability is needed.

## 8f. `routine fmt`

There is one way to lay out code, and `routine fmt` applies it. It changes files
in place and prints their names; `--check` only lists files that aren't tidy, and
fails if there are any. Without a path it does the current folder. `routine fmt -`
reads from stdin and writes to stdout.

- Four spaces per level. A line that goes on (`uses` or `|` at its start) is
  indented one level more.
- One space around operators, none inside brackets. Never more than one blank
  line, and none next to the edges of a block.
- The arrows of `match` and `first` arms on lines that follow each other line
  up, and so do comments after code, two spaces from the longest line.
- Line breaks, comments and the inside of strings stay as they are.

A file with a syntax error isn't touched. The result always has the same tokens
as the original; `fmt` checks that before writing.

## 9. Docs and `routine doc`

- `##` comments directly above a routine or type are its documentation.
- `routine doc file.rn` prints Markdown: the supervision tree from `main`
  (spawns reached through plain calls included), and for every routine its
  signature, docs, capabilities, calls and spawns.
- `routine doc file.rn --run` also runs the program and adds measured data
  per routine: runs, average and maximum time, peak memory (including
  per-message scratch memory), restarts and failures. Only `main` and
  spawned routines are measured; plain calls count toward their caller.
- The same numbers can be collected from any run with
  `ROUTINE_PROFILE=<file>`.

## Full example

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
## Fails if the result doesn't fit in an i8.
rn double(i8 x, i8 y) <- i8 | error {
    return checked((x ** 2) * y)?
}
```

## Open questions

- `store[K, V]`: a map that many routines can read and write (see section 8a).
- `defer`: left out unless real programs need it.
- Starting very small subroutines is slow, about 17 microseconds each.
