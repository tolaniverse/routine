#!/usr/bin/env python3
"""Builds the website into site/dist from this repository's own files.

    python3 site/build.py [path to the routine command]

The docs come from SPEC.md, README.md and editors/README.md. Every sample on the
landing page and the case study is compiled, and the build fails if one doesn't. Needs Python 3.9+.
"""
import html
import json
import pathlib
import re
import shutil
import subprocess
import sys

import navbox

SITE = pathlib.Path(__file__).resolve().parent
ROOT = SITE.parent
DIST = SITE / "dist"
REPO = "https://github.com/tolaniverse/routine"
URL = "https://tolaniverse.github.io/routine/"
# The link preview images: what each one says, and the docs pages that use it. All other pages use "preview".
PREVIEWS = {
    "preview": ("Routine: a systems language for jobs that crash at 3am", []),
    "preview-crash": ("One worker is down. Nobody else noticed. A task tree with one crashed worker and four running tasks.",
                      ["spawn", "supervision", "inboxes", "waiting"]),
    "preview-access": ("Your photo backup doesn't need your SSH key. The compiler refuses to read ../.ssh/id_rsa.",
                       ["capabilities", "packages", "std"]),
}
ROUTINE = sys.argv[1] if len(sys.argv) > 1 else "routine"


def read(path):
    return (ROOT / path).read_text(encoding="utf-8")


def find(pattern, text, what):
    m = re.search(pattern, text, re.S | re.M)
    if not m:
        sys.exit(f"site: cannot find {what}")
    return m


# ---------- facts ----------

VERSION = find(r'^version = "([^"]+)"', read("Cargo.toml"), "the version")[1]
RUST = find(r'^rust-version = "([^"]+)"', read("Cargo.toml"), "the Rust version")[1]
KEYWORDS = re.findall(r'"(\w+)" => Kw::', find(r"^fn keyword.*?^}", read("src/lexer.rs"), "the keywords")[0])


# ---------- code ----------

TYPES = "i8 i16 i32 i64 u8 u16 u32 u64 f64 bool str void error duration map".split()
TOKEN = re.compile(
    r'(?P<c>#[^\n]*)|(?P<s>"(?:\\.|[^"\\\n])*"|\'(?:\\.|[^\'\\\n])\')|(?P<o><-|->)|(?P<n>\b\d[\w.]*\b(?<!\.))|(?P<w>[A-Za-z_]\w*)|(?P<x>.)',
    re.S,
)


def paint(code):
    """Routine code as HTML with colors."""
    out = []
    last = ""
    for m in TOKEN.finditer(code):
        text, kind = m[0], m.lastgroup
        cls = {"c": "c", "s": "s", "o": "o", "n": "n"}.get(kind)
        if kind == "w":
            after = code[m.end() : m.end() + 1]
            if last == ".":
                cls = "t" if text[0].isupper() else None
            elif text == "error" and (after == "(" or last == "-"):  # error("..."), on-error
                cls = None
            elif text in TYPES or text[0].isupper():
                cls = "t"
            elif text in KEYWORDS:
                cls = "k"
            elif last == "rn":
                cls = "f"
        out.append(f'<span class="{cls}">{html.escape(text)}</span>' if cls else html.escape(text))
        if text.strip():
            last = text
    return "".join(out)


SHELL = re.compile(r"^(\$ |#? ?(routine|cargo|cat|cd|npm|npx|code|apt|kill|curl|git)\b)")


def code_block(code, lang=""):
    first = next((l for l in code.split("\n") if l.strip()), "")
    if lang in ("", "routine") and not SHELL.match(first):
        return f'<pre class="code"><code>{paint(code)}</code></pre>'
    body = html.escape(code)
    if not lang:
        body = re.sub(r"(^|\s)(#.*)$", r'\1<span class="c">\2</span>', body, flags=re.M)
    return f'<pre class="code"><code>{body}</code></pre>'


# ---------- Markdown: only what these files use ----------

LINKS = {}  # links in the Markdown files -> pages here


def inline(text):
    keep = []

    def hold(s):
        keep.append(s)
        return f"\0{len(keep) - 1}\0"

    text = re.sub(r"`([^`]+)`", lambda m: hold(f"<code>{html.escape(m[1])}</code>"), text)
    text = html.escape(text, quote=False)

    def link(m):
        to = m[2]
        if not re.match(r"https?://|\w+\.html$", to):
            to = LINKS.get(to, f"{REPO}/blob/main/{to}")
        return f'<a href="{html.escape(to)}">{m[1]}</a>'

    text = re.sub(r"\[([^\]]+)\]\(([^)]+)\)", link, text)
    text = re.sub(r"\*\*(.+?)\*\*", r"<strong>\1</strong>", text)
    return re.sub(r"\0(\d+)\0", lambda m: keep[int(m[1])], text)


def plain(text):
    return re.sub(r"[`*]|\[([^\]]+)\]\([^)]+\)", lambda m: m[1] or "", text)


def slug(text):
    return re.sub(r"[^a-z0-9]+", "-", plain(text).lower()).strip("-")


def cells(row):
    parts = re.split(r"(?<!\\)\|", row.strip().strip("|") if not row.strip().endswith(r"\|") else row.strip()[1:])
    return [p.strip().replace(r"\|", "|") for p in parts]


LIST = re.compile(r"^(\s*)([-*]|\d+\.) +(.*)$")


def markdown(text):
    """Returns the HTML and its `###` headings as (slug, title)."""
    lines = text.strip("\n").split("\n")
    out, heads, i = [], [], 0
    while i < len(lines):
        line = lines[i]
        if not line.strip():
            i += 1
        elif line.lstrip().startswith("```"):
            pad, lang = len(line) - len(line.lstrip()), line.strip()[3:]
            end = next((j for j in range(i + 1, len(lines)) if lines[j].strip() == "```"), None)
            if end is None:
                sys.exit(f"site: a code block isn't closed: {line}")
            out.append(code_block("\n".join(l[pad:] for l in lines[i + 1 : end]), lang))
            i = end + 1
        elif line.startswith("###"):
            title = line.lstrip("#").strip()
            heads.append((slug(title), plain(title)))
            out.append(f'<h2 id="{slug(title)}">{inline(title)}</h2>')
            i += 1
        elif line.startswith("|") and i + 1 < len(lines) and re.match(r"^\|[-| :]+\|$", lines[i + 1]):
            head = cells(line)
            i += 2
            rows = []
            while i < len(lines) and lines[i].startswith("|"):
                rows.append(cells(lines[i]))
                i += 1
            th = "".join(f"<th>{inline(c)}</th>" for c in head)
            body = "".join("<tr>" + "".join(f"<td>{inline(c)}</td>" for c in r) + "</tr>" for r in rows)
            out.append(f'<div class="table"><table><thead><tr>{th}</tr></thead><tbody>{body}</tbody></table></div>')
        elif LIST.match(line):
            tag = "ol" if LIST.match(line)[2][0].isdigit() else "ul"
            indent, items = len(LIST.match(line)[1]), []
            while i < len(lines):
                m = LIST.match(lines[i])
                if m and len(m[1]) == indent and (m[2][0].isdigit()) == (tag == "ol"):
                    items.append([m[3]])
                elif items and (lines[i].startswith(" " * (indent + 2)) or not lines[i].strip() and i + 1 < len(lines) and lines[i + 1].startswith(" " * (indent + 2))):
                    items[-1].append(lines[i][indent + 2 :] if tag == "ul" else lines[i][indent + 3 :])
                else:
                    break
                i += 1
            html_items = []
            for item in items:
                inner = markdown("\n".join(item))[0]
                html_items.append("<li>" + re.sub(r"^<p>(.*?)</p>", r"\1", inner, count=1, flags=re.S) + "</li>")
            out.append(f"<{tag}>{''.join(html_items)}</{tag}>")
        else:
            part = []
            while i < len(lines) and lines[i].strip() and not (part and (lines[i].startswith(("```", "|-", "###")) or LIST.match(lines[i]))):
                part.append(lines[i].strip())
                i += 1
            joined = " ".join(part)
            # A line that's only bold is a small heading.
            alone = re.fullmatch(r"\*\*([^*]+)\*\*", joined)
            if alone:
                heads.append((slug(alone[1]), plain(alone[1])))
                out.append(f'<h2 id="{slug(alone[1])}">{inline(alone[1])}</h2>')
            else:
                out.append(f"<p>{inline(joined)}</p>")
    return "\n".join(out), heads


# ---------- pages ----------


def sections(text):
    """`## ` sections outside code: title -> body, in order."""
    out, title, fence = {}, None, False
    for line in text.split("\n"):
        if line.startswith("```"):
            fence = not fence
        if line.startswith("## ") and not fence:
            title = line[3:].strip()
            out[title] = []
        elif title:
            out[title].append(line)
    return {t: "\n".join(b) for t, b in out.items()}


SPEC = sections(read("SPEC.md"))
README = sections(read("README.md"))
EDITORS = read("editors/README.md").split("\n", 1)[1]


def spec(number):
    for title, body in SPEC.items():
        if title.split(" ")[0] == f"{number}.":
            return body, f"{REPO}/blob/main/SPEC.md#{github_anchor(title)}"
    sys.exit(f"site: SPEC.md has no section {number}")


def github_anchor(title):
    return re.sub(r"[^\w\- ]", "", title.lower()).replace(" ", "-")


def from_readme(*titles):
    body = "\n\n".join((f"### {t}\n\n" if n else "") + README[t] for n, t in enumerate(titles))
    return body, f"{REPO}/blob/main/README.md"


HELLO = (SITE / "snippets/hello.rn").read_text()
HELLO_PAGE = f"""Save this as `hello.rn`:

```
{HELLO}```

Then compile and run it:

```
$ routine run hello.rn
Hello, tolani
answer: 12
```

- `rn` defines a routine. A program starts at `rn main`.
- A variable can't change unless you mark it `mut`. An unused variable is an
  error, so nothing in here is "for later".
- `double` can fail, so its type is `i8 | error`. Without the `catch`, this
  program doesn't compile. Even hello world has to have a plan.
- `checked(...)` turns a number overflow into an error, and `?` returns that
  error to the caller. Without `checked`, an overflow crashes the routine.

Next: the [other commands](commands.html), such as `routine build` and
`routine test`.
"""

GROUPS = [
    ("Start", [
        ("install", "Install", "", lambda: from_readme("Install")),
        ("commands", "Commands", "", lambda: from_readme("Commands", "Settings")),
        ("hello", "Hello, routine", "", lambda: (HELLO_PAGE, f"{REPO}/blob/main/site/build.py")),
        ("examples", "Examples", "", lambda: from_readme("Examples")),
        ("editors", "Editors", "", lambda: (EDITORS.replace("\n## ", "\n### "), f"{REPO}/blob/main/editors/README.md")),
    ]),
    ("Language", [
        ("basics", "Comments, strings, keywords", "1", None),
        ("modules", "Modules", "2", None),
        ("packages", "Packages", "2a", None),
        ("routines", "Routines", "3", None),
        ("closures", "Inline routines", "3a", None),
        ("spawn", "Subroutines and spawn", "4", None),
        ("supervision", "Supervision", "5", None),
        ("inboxes", "Inboxes", "6", None),
        ("waiting", "Waiting", "6a", None),
        ("types", "Types and generics", "6b", None),
        ("errors", "Errors", "7", None),
        ("overflow", "Overflow", "7a", None),
        ("text-and-bits", "Bits, strings, slices", "7b", None),
        ("loops", "Loop control", "7c", None),
        ("decimals-and-maps", "Decimals and maps", "7d", None),
        ("memory", "Memory", "8", None),
        ("shared-data", "Shared data", "8a", None),
        ("capabilities", "Capabilities", "8b", None),
    ]),
    ("Standard library", [
        ("std", "std modules", "8c", None),
        ("std-net", "std.net", "8d", None),
        ("std-json", "std.json", "8e", None),
    ]),
    ("Tooling", [
        ("fmt", "routine fmt", "8f", None),
        ("doc", "routine doc", "9", None),
    ]),
]
PAGES = [(group, *page) for group, pages in GROUPS for page in pages]

# What search results and link previews say about each page.
DESCRIPTIONS = {
    "install": "One cargo command and a C compiler, on macOS or Linux. Then a hello world, to prove it worked.",
    "commands": "Run, build, check, format, test and document your code: every routine command, with examples.",
    "hello": "Your first Routine program, including the error it makes you handle before it says hello.",
    "examples": "Programs to run and take apart: parallel jobs, an HTTP server, a JSON API client, traceroute and more.",
    "editors": "Errors as you type, hover, completion and formatting on save, for Neovim, VS Code and other LSP editors.",
    "basics": "Comments, strings, names and the full list of keywords. It's a short list.",
    "modules": "How to split a program into files, and choose what the rest of it gets to see.",
    "packages": "Packages come from git, are locked by hash, and get no permissions unless you grant them.",
    "routines": "Parameters, return values and types: how to write a routine, the one way to define code.",
    "closures": "Small routines written in place, and what they copy from the code around them.",
    "spawn": "Run lines in parallel and wait for all of them, or keep the first that succeeds and stop the rest.",
    "supervision": "What happens after a crash: who restarts the task, how long it waits and when it gives up.",
    "inboxes": "Queues between routines. A full inbox makes the sender wait, so a fast one can't bury a slow one.",
    "waiting": "Wait for everything, for the first success, or for whichever message or timer is ready first.",
    "types": "Numbers, lists, structs, unions, generics and interfaces. No null and no classes.",
    "errors": "Errors are values: catch them or pass them up with ?. Ignoring one doesn't compile.",
    "overflow": "Numbers that don't fit crash by default. Use checked for an error, or wrap if you meant it.",
    "text-and-bits": "Bit operators, string methods, slices and parsing numbers from text.",
    "loops": "How break and continue work, and comparing simple unions with ==.",
    "decimals-and-maps": "f64 decimals that are always a finite number, never NaN, and maps from keys to values.",
    "memory": "Each routine owns its memory, and all of it is freed when the routine ends. No garbage collector.",
    "shared-data": "Routines can't write to the same memory. Here are the two ways to share data anyway.",
    "capabilities": "A routine lists the files, hosts and commands it uses. Anything else is refused.",
    "std": "Files, commands, time, lists and jobs: the standard library, and the permission each part needs.",
    "std-net": "DNS, TCP, UDP, TLS, HTTP and ping, with a timeout on every wait.",
    "std-json": "Read JSON into your own types and write it back. Errors name the exact field that's wrong.",
    "fmt": "One way to lay out code, applied by one command. There's nothing left to argue about.",
    "doc": "Turn ## comments into documentation, with what each routine can access and what it starts.",
}


def preview(name=""):
    """The picture that chat apps and social sites show for a link. site/preview.html is the source."""
    image = next((i for i, (_, names) in PREVIEWS.items() if name in names), "preview")
    if not (SITE / "assets" / f"{image}.png").exists():
        sys.exit(f"site: assets/{image}.png is missing; make it from site/preview.html")
    alt = html.escape(PREVIEWS[image][0], quote=True)
    return (f'<meta property="og:site_name" content="Routine">\n<meta property="og:image" content="{URL}assets/{image}.png">\n'
            '<meta property="og:image:width" content="1200">\n<meta property="og:image:height" content="630">\n'
            f'<meta property="og:image:alt" content="{alt}">\n<meta name="twitter:card" content="summary_large_image">')


def picture(scene, label, caption):
    """A picture that pixels.js draws. The label is what screen readers get."""
    return (f'<figure class="fig"><canvas class="pic" data-scene="{scene}" role="img" aria-label="{html.escape(label, quote=True)}"></canvas>'
            f'<figcaption>{caption}</figcaption></figure>')


SPAWNS = '<div class="figs">' + picture(
    "all", "Three lines start together and finish at different times. The block ends when the last one finishes.",
    "<code>spawn { }</code> waits for every line.",
) + picture(
    "first", "Three lines start together. The first to succeed wins, and the other two are stopped.",
    "<code>spawn first { }</code> keeps the first line that succeeds and stops the rest.",
) + "</div>"

RESTARTS = '<div class="figs">' + picture(
    "restart", "A line crashes twice and is restarted each time. The third run finishes.",
    "<code>restart(on-error)</code>: a line that crashes starts again, up to the maximum you set.",
) + "</div>"

POLICIES = """
<div class="policy" data-policy>
<p>Pick a policy to see when a subroutine comes back.</p>
<div role="group" aria-label="Restart policy" class="picks">
<button type="button" data-p="never">never</button><button type="button" data-p="on-error" aria-pressed="true">on-error</button><button type="button" data-p="always">always</button>
</div>
<dl aria-live="polite"><div><dt>After a crash</dt><dd data-o="0">Restarts</dd></div><div><dt>After returning an error</dt><dd data-o="1">Restarts</dd></div><div><dt>After a normal return</dt><dd data-o="2">Done</dd></div></dl>
</div>
"""


def fill(template, values):
    page = (SITE / "templates" / template).read_text(encoding="utf-8")
    page = page.replace("{{mark}}", (SITE / "templates/mark.svg").read_text().strip())
    for k, v in values.items():
        page = page.replace("{{" + k + "}}", str(v))
    left = re.findall(r"\{\{\w+\}\}", page)
    if left:
        sys.exit(f"site: {template} still has {left}")
    return page


def index_routines(content, name, title, taken):
    """Gives table rows that describe routines an id, and lists them for search."""
    found = []

    def row(m):
        names = [n for cell in re.findall(r"<td>(.*?)</td>", m[1])[:2] for n in re.findall(r"<code>(?:\w+\.)?([a-z_]\w*)\(", cell)]
        new = [n for n in dict.fromkeys(names) if n not in taken]
        if not new:
            return m[0]
        taken.update(new)
        text = re.sub(r"\s+", " ", html.unescape(re.sub(r"<[^>]+>", " ", m[1].replace("</td>", " · </td>")))).strip(" ·")
        found.extend({"u": f"{name}.html#fn-{new[0]}", "t": n, "g": title, "x": text} for n in new)
        return f'<tr id="fn-{new[0]}">{m[1]}</tr>'

    return re.sub(r"<tr>((?:<td>.*?</td>)+)</tr>", row, content), found


def check_commands():
    """Everything `routine --help` lists must be on the Commands page."""
    usage = find(r'const USAGE.*?";', read("src/main.rs"), "the list of commands")[0]
    missing = [c for c in re.findall(r"^  routine (\S+)", usage, re.M) if f"`routine {c.strip(chr(34) + ';')}" not in README["Commands"]]
    if missing:
        sys.exit(f"site: README.md doesn't describe: {', '.join(missing)}")


def build_docs():
    check_commands()
    search = []
    for group, name, title, number, _ in PAGES:
        LINKS.setdefault(title, f"{name}.html")
    LINKS["editors/README.md"] = "editors.html"
    for n, (group, name, title, number, source) in enumerate(PAGES):
        body, edit = source() if source else spec(number)
        content, heads = markdown(body)
        if name == "supervision":
            content = content.replace("</pre>", "</pre>" + RESTARTS + POLICIES, 1)
        if name == "spawn":
            content = content.replace("</pre>", "</pre>" + SPAWNS, 1)
        routines = []
        if group == "Standard library":
            content, routines = index_routines(content, name, title, set())
        side = ""
        for g, pages in GROUPS:
            links = "".join(
                f'<a href="{p[0]}.html"{" aria-current=page" if p[0] == name else ""}><span>{p[2]}</span>{html.escape(p[1])}</a>' for p in pages
            )
            side += f"<h2>{g}</h2>{links}"
        toc = "".join(f'<a href="#{s}">{html.escape(t)}</a>' for s, t in heads)
        near = ""
        for step, label, cls in ((-1, "&lt;- previous", "prev"), (1, "next -&gt;", "next")):
            if 0 <= n + step < len(PAGES):
                p = PAGES[n + step]
                near += f'<a class="{cls}" href="{p[1]}.html"><span>{label}</span>{html.escape(p[2])}</a>'
        page = fill("docs.html", {
            "title": html.escape(title), "group": group, "number": f"§{number}" if number else "", "side": side, "content": content,
            "toc": f'<div class="toc"><h2>On this page</h2>{toc}</div>' if len(heads) > 1 else "", "near": near, "edit": html.escape(edit),
            "version": VERSION, "repo": REPO, "description": html.escape(DESCRIPTIONS[name]),
            "name": name, "site": URL, "preview": preview(name),
        })
        (DIST / "docs" / f"{name}.html").write_text(page, encoding="utf-8")
        # Search: one entry per page and per heading.
        parts = re.split(r'<h2 id="([^"]+)">(.*?)</h2>', content)
        text = lambda h: re.sub(r"\s+", " ", html.unescape(re.sub(r"<[^>]+>", " ", h))).strip()
        search.append({"u": f"{name}.html", "t": title, "g": group, "x": text(parts[0])})
        search.extend(routines)
        for k in range(1, len(parts), 3):
            search.append({"u": f"{name}.html#{parts[k]}", "t": text(parts[k + 1]), "g": title, "x": text(parts[k + 2])})
    (DIST / "assets/search.js").write_text("window.SEARCH=" + json.dumps(search, ensure_ascii=False, separators=(",", ":")) + ";\n", encoding="utf-8")
    (DIST / "docs/index.html").write_text('<!doctype html><meta charset="utf-8"><title>Routine docs</title><meta http-equiv="refresh" content="0; url=install.html"><a href="install.html">Docs</a>\n')


def check(code, name):
    """What `routine check` says about some code."""
    tmp = DIST / f"{name}.rn"
    tmp.write_text(code, encoding="utf-8")
    try:
        r = subprocess.run([ROUTINE, "check", tmp.name], cwd=DIST, capture_output=True, text=True, timeout=60)
    except FileNotFoundError:
        sys.exit(f"site: cannot run `{ROUTINE}`; give the path to the routine command")
    finally:
        tmp.unlink()
    return r.returncode, r.stderr.strip()


def numbered(code):
    return "\n".join(f'<span class="ln">{n:>2}</span>  {l}' for n, l in enumerate(paint(code.rstrip("\n")).split("\n"), 1))


def build_home():
    snippets = {f.stem: f.read_text(encoding="utf-8") for f in (SITE / "snippets").glob("*.rn")}
    for name, code in snippets.items():
        status, errors = check(code, name)
        if status:
            sys.exit(f"site: snippets/{name}.rn doesn't compile:\n{errors}")
    good, bad = "./photos/lagos.jpg", "../.ssh/id_rsa"
    denied, why = check(snippets["backup"].replace(good, bad), "backup")
    if not denied or bad not in why or "\n" in why:
        sys.exit(f"site: the capability example should fail with one error, got: {why}")
    shown = snippets["backup"][snippets["backup"].index("rn backup") : snippets["backup"].index("\nrn main")].rstrip()
    backup = paint(shown).replace(html.escape(f'"{good}"'), '"<span data-path>' + good + '</span>"', 1)
    assert "data-path" in backup
    page = fill("index.html", {
        "version": VERSION, "site": URL, "preview": preview(), "rust": RUST, "repo": REPO, "hello": numbered(snippets["hello"]), "backup": backup,
        "pages": paint(snippets["pages"].rstrip()),
        "denied": html.escape(why, quote=True), "good": good, "bad": bad,
    })
    (DIST / "index.html").write_text(page, encoding="utf-8")
    page = fill("scheduler.html", {"version": VERSION, "site": URL, "preview": preview(), "repo": REPO, "agent": numbered(snippets["agent"]),
                                   "lines": sum(len(f.read_text(encoding="utf-8").splitlines()) for part in ("agent", "controller") for f in (ROOT / "examples/scheduler" / part).glob("*.rn"))})
    (DIST / "scheduler.html").write_text(page, encoding="utf-8")
    print(f"site: version {VERSION}, {len(PAGES)} docs pages -> {DIST}")


def check_links():
    """Every link inside the site must lead somewhere."""
    ids, bad = {}, []
    pages = list(DIST.rglob("*.html"))
    for p in pages:
        ids[p] = set(re.findall(r'\bid="([^"]+)"', p.read_text(encoding="utf-8")))
    for p in pages:
        for to in re.findall(r'(?:href|src)="([^"]+)"', p.read_text(encoding="utf-8")):
            if re.match(r"(https?:|data:|mailto:)", to):
                continue
            path, _, anchor = to.partition("#")
            target = (p.parent / path).resolve() if path else p
            if target.is_dir():
                target /= "index.html"
            if not target.exists() or anchor and anchor not in ids.get(target, ()):
                bad.append(f"{p.relative_to(DIST)} -> {to}")
    if bad:
        sys.exit("site: broken links:\n  " + "\n  ".join(bad))


if __name__ == "__main__":
    if DIST.exists():
        shutil.rmtree(DIST)
    (DIST / "docs").mkdir(parents=True)
    shutil.copytree(SITE / "assets", DIST / "assets")
    with open(DIST / "assets/style.css", "a", encoding="utf-8") as f:
        f.write(navbox.css())
    build_docs()
    build_home()
    check_links()
