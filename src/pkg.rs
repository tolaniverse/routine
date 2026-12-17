//! Packages (SPEC 2a): routine.mod, routine.lock, the shared cache, and
//! fetching with git.
//!
//! - Builds call `open`: it reads both files, downloads commits that are in
//!   the lock but not in the cache, and never changes the lock.
//! - `routine add`, `remove`, `update` and `fetch` call `sync`, which may look
//!   up tags and write the lock.
//! - Every package is one folder in the cache per commit, holding only the
//!   files Routine reads, and its hash must match the lock.

use crate::ast::{caps_cover_all, caps_to_string, normalize_caps, Cap, CapKind};
use crate::sha256::Sha256;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const MOD: &str = "routine.mod";
pub const LOCK: &str = "routine.lock";
const LOCK_HEAD: &str = "# routine.lock: written by routine add, remove, update and fetch. Commit it; don't edit it.";

// ---------------------------------------------------------------- versions

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Semver(pub u64, pub u64, pub u64);

impl Semver {
    pub fn parse(s: &str) -> Option<Semver> {
        let parts: Vec<&str> = s.strip_prefix('v')?.split('.').collect();
        let n = |x: &str| -> Option<u64> {
            (!x.is_empty() && x.len() < 10 && x.bytes().all(|b| b.is_ascii_digit()) && (x == "0" || !x.starts_with('0'))).then(|| x.parse().ok())?
        };
        match parts.as_slice() {
            [a, b, c] => Some(Semver(n(a)?, n(b)?, n(c)?)),
            _ => None,
        }
    }

    /// Versions on one line can be mixed: the same MAJOR, or below v1 the
    /// same MINOR.
    pub fn line(self) -> (u64, u64) {
        if self.0 == 0 { (0, self.1) } else { (self.0, 0) }
    }

    fn line_name(self) -> String {
        if self.0 == 0 { format!("v0.{}", self.1) } else { format!("v{}", self.0) }
    }
}

impl fmt::Display for Semver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}.{}.{}", self.0, self.1, self.2)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Version {
    Tag(Semver),
    Commit(String),
    Folder(String),
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Version::Tag(v) => v.fmt(f),
            Version::Commit(c) | Version::Folder(c) => f.write_str(c),
        }
    }
}

fn is_commit(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn version(s: &str) -> Result<Version, String> {
    if s.starts_with('.') || s.starts_with('/') {
        return Ok(Version::Folder(s.to_string()));
    }
    if is_commit(s) {
        return Ok(Version::Commit(s.to_string()));
    }
    Semver::parse(s)
        .map(Version::Tag)
        .ok_or_else(|| format!("`{s}` isn't a version; write a tag like `v1.2.0`, a full 40-character commit hash, or a folder like `../shared`"))
}

// ---------------------------------------------------------------- routine.mod

#[derive(Clone, Debug)]
pub struct Need {
    pub path: String,
    pub version: Version,
    pub name: String,
    /// What the package may use, and how it was written.
    pub caps: Vec<Cap>,
    pub line: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Manifest {
    /// The folder `routine.mod` is in.
    pub dir: PathBuf,
    pub package: Option<String>,
    pub needs: Vec<Need>,
}

/// `host/owner/repo[/folder...]`, as SPEC 2a describes.
pub fn check_path(path: &str) -> Result<(), String> {
    let parts: Vec<&str> = path.split('/').collect();
    let good = |p: &&str| !p.is_empty() && !p.starts_with('.') && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-~".contains(&b));
    let host = parts[0];
    if parts.len() < 3 || !parts.iter().all(good) || !host.contains('.') || host.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(format!("`{path}` isn't a package path; write it like `github.com/owner/repo`"));
    }
    Ok(())
}

/// The rest of `line` after its first `n` words.
fn after_word(line: &str, n: usize) -> &str {
    let mut rest = line.trim_start();
    for _ in 0..n {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        rest = rest[end..].trim_start();
    }
    rest
}

fn is_name(s: &str) -> bool {
    if ["none", "true", "false", "std"].contains(&s) {
        return false;
    }
    matches!(crate::lexer::lex(s).as_deref(), Ok([t, ..]) if t.tok == crate::lexer::Tok::Ident(s.to_string()))
}

/// What a `uses` grant allows, read like a routine's `uses` line.
fn grant(text: &str) -> Result<Vec<Cap>, String> {
    let src = format!("rn granted uses {text} {{\n}}\n");
    let toks = crate::lexer::lex(&src).map_err(|d| d.message)?;
    let names = crate::parser::Names::new("", HashMap::new(), HashSet::new());
    let prog = crate::parser::parse_tokens(toks, names).map_err(|d| d.message)?;
    let caps = prog.routines.first().and_then(|r| r.uses.clone()).unwrap_or_default();
    if caps.iter().any(|c| matches!(c.kind, CapKind::Param | CapKind::Infer | CapKind::Hole)) {
        return Err(format!("`{text}` isn't something a package can be granted"));
    }
    Ok(normalize_caps(caps))
}

/// Strip a `#` comment, unless it's inside quotes.
fn uncomment(line: &str) -> &str {
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted => return &line[..i],
            _ => {}
        }
    }
    line
}

pub fn parse_manifest(text: &str, dir: &Path) -> Result<Manifest, (usize, String)> {
    let mut m = Manifest { dir: dir.to_path_buf(), ..Default::default() };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let line = uncomment(raw).trim();
        let mut words = line.split_whitespace();
        match words.next() {
            None => {}
            Some("package") => {
                let path = words.next().ok_or((n, "`package` needs a path".to_string()))?;
                check_path(path).map_err(|e| (n, e))?;
                if m.package.is_some() {
                    return Err((n, "there can only be one `package` line".into()));
                }
                if words.next().is_some() {
                    return Err((n, "`package` takes only a path".into()));
                }
                m.package = Some(path.to_string());
            }
            Some("need") => {
                let (Some(path), Some(v)) = (words.next(), words.next()) else {
                    return Err((n, "write `need <path> <version>`, like `need github.com/acme/shared v1.2.0`".into()));
                };
                check_path(path).map_err(|e| (n, e))?;
                let version = version(v).map_err(|e| (n, e))?;
                let mut name = path.rsplit('/').next().unwrap_or(path).to_string();
                let rest: Vec<&str> = words.collect();
                let mut at = 0;
                let explicit = rest.first() == Some(&"as");
                if explicit {
                    name = rest.get(1).ok_or((n, "`as` needs a name".to_string()))?.to_string();
                    at = 2;
                }
                let mut caps = Vec::new();
                match rest.get(at) {
                    None => {}
                    Some(&"uses") => {
                        // The rest of the line, spaces and all.
                        let text = after_word(line, 4 + at).trim();
                        if text.is_empty() {
                            return Err((n, "`uses` needs what the package may use, like `uses net(\"api.example.com:443\")`".into()));
                        }
                        caps = grant(text).map_err(|e| (n, e))?;
                    }
                    Some(w) => return Err((n, format!("expected `as` or `uses`, found `{w}`"))),
                }
                if !is_name(&name) {
                    let why = if explicit { format!("`{name}` can't be a name") } else { format!("`{name}` can't be a name; add `as <name>`") };
                    return Err((n, why));
                }
                if crate::check::STD_MODULES.iter().any(|(_, s)| *s == name) || ["std", "list", "jobs"].contains(&name.as_str()) {
                    return Err((n, format!("`{name}` is a standard module's name; add `as <name>`")));
                }
                if let Some(o) = m.needs.iter().find(|o| o.path == path) {
                    return Err((n, format!("`{path}` is already needed on line {}", o.line)));
                }
                if let Some(o) = m.needs.iter().find(|o| o.name == name) {
                    return Err((n, format!("two packages are called `{name}` (line {} too); give one a name with `as`", o.line)));
                }
                m.needs.push(Need { path: path.to_string(), version, name, caps, line: n });
            }
            Some(w) => return Err((n, format!("expected `package` or `need`, found `{w}`"))),
        }
    }
    Ok(m)
}

fn read_manifest(dir: &Path) -> Result<Option<Manifest>, String> {
    let file = dir.join(MOD);
    match std::fs::read_to_string(&file) {
        Ok(text) => parse_manifest(&text, dir).map(Some).map_err(|(n, e)| format!("{} line {n}: {e}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", file.display())),
    }
}

/// The folder of the nearest `routine.mod`, from `dir` up.
pub fn find_project(dir: &Path) -> Option<PathBuf> {
    let dir = crate::load::canonical(if dir.as_os_str().is_empty() { Path::new(".") } else { dir });
    dir.ancestors().find(|d| d.join(MOD).is_file()).map(Path::to_path_buf)
}

// ---------------------------------------------------------------- routine.lock

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locked {
    pub path: String,
    /// The repo's part of the path, and the folder in it.
    pub repo: String,
    pub sub: String,
    pub version: Version,
    pub commit: String,
    pub hash: String,
}

fn parse_lock(text: &str) -> Result<Vec<Locked>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = uncomment(line).trim();
        if line.is_empty() {
            continue;
        }
        let bad = || format!("routine.lock line {}: this line is damaged; run `routine fetch` to write it again", i + 1);
        let w: Vec<&str> = line.split_whitespace().collect();
        let [at, v, commit, hash] = w.as_slice() else { return Err(bad()) };
        let (repo, sub) = at.split_once("//").unwrap_or((at, ""));
        let path = if sub.is_empty() { repo.to_string() } else { format!("{repo}/{sub}") };
        let version = version(v).map_err(|_| bad())?;
        if check_path(&path).is_err() || !is_commit(commit) || !hash.starts_with("sha256-") || matches!(version, Version::Folder(_)) {
            return Err(bad());
        }
        out.push(Locked { path, repo: repo.into(), sub: sub.into(), version, commit: commit.to_string(), hash: hash.to_string() });
    }
    Ok(out)
}

fn lock_text(entries: &[Locked]) -> String {
    let mut lines: Vec<String> = entries
        .iter()
        .map(|e| {
            let at = if e.sub.is_empty() { e.repo.clone() } else { format!("{}//{}", e.repo, e.sub) };
            format!("{at} {} {} {}", e.version, e.commit, e.hash)
        })
        .collect();
    lines.sort();
    format!("{LOCK_HEAD}\n{}", lines.iter().map(|l| format!("{l}\n")).collect::<String>())
}

// ---------------------------------------------------------------- git and the cache

/// A repo, the folder in it, and its tags with their commits.
type RepoTags = (String, String, Vec<(String, String)>);

/// Where packages are kept, and how git is run.
pub struct Ctx {
    pub cache: PathBuf,
    /// `-c key=value` settings for git, for tests.
    pub git_config: Vec<String>,
    /// Report what is downloaded.
    pub say: bool,
    /// Hash cached packages again instead of trusting what was stored.
    pub verify: bool,
    /// One download at a time per repo.
    pub busy: std::sync::Mutex<HashMap<String, std::sync::Arc<std::sync::Mutex<()>>>>,
}

impl Ctx {
    pub fn from_env() -> Ctx {
        let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let cache = set("ROUTINE_CACHE")
            .or_else(|| set("XDG_CACHE_HOME").map(|c| c.join("routine")))
            .or_else(|| set("HOME").map(|h| h.join(".cache/routine")))
            .unwrap_or_else(|| std::env::temp_dir().join("routine-cache"));
        Ctx::new(cache)
    }

    pub fn new(cache: PathBuf) -> Ctx {
        Ctx { cache, git_config: Vec::new(), say: false, verify: false, busy: Default::default() }
    }

    fn git(&self) -> Command {
        let mut c = Command::new("git");
        for kv in &self.git_config {
            c.arg("-c").arg(kv);
        }
        c.stdin(Stdio::null());
        c
    }

    /// Run git; on failure, its message.
    fn run(&self, args: &[&str], at: Option<&Path>, quiet: bool) -> Result<Vec<u8>, String> {
        let mut c = self.git();
        if let Some(dir) = at {
            c.arg("-C").arg(dir);
        }
        c.args(args);
        if quiet {
            c.env("GIT_TERMINAL_PROMPT", "0").env("GIT_ASKPASS", "").env("SSH_ASKPASS", "");
        }
        let out = c.output().map_err(|e| format!("Routine needs `git` to fetch packages, but it can't be run ({e})"))?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            let why = String::from_utf8_lossy(&out.stderr);
            let lines: Vec<&str> = why.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            let first = lines.iter().find(|l| l.starts_with("fatal:") || l.starts_with("error:")).or(lines.last()).copied().unwrap_or("git failed");
            let first = first.strip_prefix("fatal:").or_else(|| first.strip_prefix("error:")).unwrap_or(first).trim();
            Err(first.trim_end_matches('.').to_string())
        }
    }

    fn url(repo: &str) -> String {
        format!("https://{repo}")
    }

    /// Tags of a repo and the commits they point to.
    fn tags(&self, repo: &str, quiet: bool) -> Result<Vec<(String, String)>, String> {
        let out = self.run(&["ls-remote", "--tags", &Ctx::url(repo)], None, quiet)?;
        let mut tags: BTreeMap<String, String> = BTreeMap::new();
        for line in String::from_utf8_lossy(&out).lines() {
            let Some((commit, r)) = line.split_once('\t') else { continue };
            let Some(tag) = r.strip_prefix("refs/tags/") else { continue };
            match tag.strip_suffix("^{}") {
                Some(t) => {
                    tags.insert(t.to_string(), commit.to_string()); // the commit an annotated tag points to
                }
                None => {
                    tags.entry(tag.to_string()).or_insert_with(|| commit.to_string());
                }
            }
        }
        Ok(tags.into_iter().collect())
    }

    /// Which part of `path` is the repo. github.com and bitbucket.org have
    /// owner/repo; other hosts may have groups, so ask.
    fn locate(&self, path: &str) -> Result<RepoTags, String> {
        let parts: Vec<&str> = path.split('/').collect();
        let fixed = ["github.com", "bitbucket.org"].contains(&parts[0]);
        let mut first = None;
        for n in 3..=parts.len() {
            let repo = parts[..n].join("/");
            match self.tags(&repo, true) {
                Ok(tags) => return Ok((repo, parts[n..].join("/"), tags)),
                Err(e) => {
                    first.get_or_insert(e);
                }
            }
            if fixed {
                break;
            }
        }
        let url = Ctx::url(&parts[..3].join("/"));
        Err(format!(
            "can't reach `{path}` ({}). If it's private, check that `git ls-remote {url}` works",
            first.unwrap_or_default()
        ))
    }

    fn package_dir(&self, path: &str, commit: &str) -> PathBuf {
        self.cache.join("pkg").join(format!("{path}@{commit}"))
    }

    /// Put a package's files for `commit` in the cache, unless they are
    /// there. Returns the folder and the hash of its files; with `want`, the
    /// hash must be that.
    fn download(&self, e: &Locked, tag: Option<&str>, want: Option<&str>) -> Result<(PathBuf, String), String> {
        let dir = self.package_dir(&e.path, &e.commit);
        if let Some(hash) = std::fs::read_to_string(dir.join(".hash")).ok().filter(|_| dir.is_dir()) {
            let hash = hash.trim().to_string();
            // Package commands look at the files again: someone may have
            // changed them. A changed copy is thrown away and fetched again.
            let intact = !self.verify || hash_folder(&dir).is_ok_and(|h| h == hash);
            if intact {
                return match want {
                    Some(w) if w != hash => Err(changed(&e.path, &e.version)),
                    _ => Ok((dir, hash)),
                };
            }
            {
                let one = self.busy.lock().unwrap().entry(e.repo.clone()).or_default().clone();
                let _held = one.lock().unwrap();
                if self.say {
                    eprintln!("the cached copy of {} {} was changed; fetching it again", e.path, e.version);
                }
                let aside = dir.with_file_name(format!(".old-{}", std::process::id()));
                if dir.is_dir() {
                    std::fs::rename(&dir, &aside).map_err(|err| format!("cannot replace {}: {err}", dir.display()))?;
                    let _ = std::fs::remove_dir_all(&aside);
                }
            }
        }
        let repo_lock = self.busy.lock().unwrap().entry(e.repo.clone()).or_default().clone();
        let _one = repo_lock.lock().unwrap();
        if dir.is_dir() {
            drop(_one);
            return self.download(e, tag, want);
        }
        let mirror = self.cache.join("git").join(format!("{}.git", e.repo));
        if !mirror.join("HEAD").exists() {
            std::fs::create_dir_all(&mirror).map_err(|err| format!("cannot write {}: {err}", mirror.display()))?;
            self.run(&["init", "--bare", "-q"], Some(&mirror), false)?;
        }
        if self.say {
            eprintln!("fetching {} {}", e.path, e.version);
        }
        let url = Ctx::url(&e.repo);
        let have = |c: &str| self.run(&["cat-file", "-e", &format!("{c}^{{commit}}")], Some(&mirror), false).is_ok();
        if !have(&e.commit) {
            let fetch = |what: &str| {
                let mut r = self.run(&["fetch", "-q", "--depth", "1", "--no-tags", &url, what], Some(&mirror), false);
                for _ in 0..5 {
                    match &r {
                        Err(why) if why.contains(".lock") => std::thread::sleep(std::time::Duration::from_millis(300)),
                        _ => break,
                    }
                    r = self.run(&["fetch", "-q", "--depth", "1", "--no-tags", &url, what], Some(&mirror), false);
                }
                r
            };
            let by_commit = fetch(&e.commit);
            if let Err(why) = by_commit {
                // Some servers only hand out commits by name.
                let r = tag.map(|t| format!("refs/tags/{t}"));
                match r {
                    Some(r) => {
                        fetch(&r)?;
                    }
                    None if why.contains("not our ref") => return Err(format!("{} has no commit {}", e.repo, e.commit)),
                    None => return Err(format!("can't fetch {} at {}: {why}", e.path, e.commit)),
                }
                if !have(&e.commit) {
                    return Err(format!(
                        "{} has no commit {}, where routine.lock says {} {} is. The tag may have been moved, or routine.lock edited; \
                         check the package before you trust it, then remove its line from routine.lock and run `routine fetch`",
                        e.repo, e.commit, e.path, e.version
                    ));
                }
            }
        }
        if !have(&e.commit) {
            return Err(format!("{} {} isn't a commit; its tag points at something else", e.path, e.version));
        }
        let files = self.files(&mirror, &e.commit, &e.sub).map_err(|why| format!("{} {}: {why}", e.path, e.version))?;
        if files.is_empty() && !e.sub.is_empty() {
            return Err(format!("`{}` has no folder `{}` at {}", e.repo, e.sub, e.version));
        }
        let hash = hash(&files);
        if want.is_some_and(|w| w != hash) {
            return Err(changed(&e.path, &e.version));
        }
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.with_file_name(format!(".tmp-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let write = || -> std::io::Result<()> {
            for (rel, bytes) in &files {
                let p = tmp.join(rel);
                std::fs::create_dir_all(p.parent().unwrap())?;
                std::fs::write(&p, bytes)?;
                let mut perm = std::fs::metadata(&p)?.permissions();
                perm.set_readonly(true);
                std::fs::set_permissions(&p, perm)?;
            }
            std::fs::create_dir_all(&tmp)?;
            std::fs::write(tmp.join(".hash"), format!("{hash}\n"))
        };
        write().map_err(|err| {
            let _ = std::fs::remove_dir_all(&tmp);
            format!("cannot write {}: {err}", tmp.display())
        })?;
        if std::fs::rename(&tmp, &dir).is_err() {
            let _ = std::fs::remove_dir_all(&tmp); // another process was first
        }
        Ok((dir, hash))
    }

    /// The files of `sub` at `commit` that Routine keeps, by path inside `sub`.
    fn files(&self, mirror: &Path, commit: &str, sub: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
        let mut args = vec!["ls-tree", "-r", "-z", "-l", commit];
        if !sub.is_empty() {
            args.extend(["--", sub]);
        }
        let list = self.run(&args, Some(mirror), false)?;
        let mut wanted: Vec<(String, String)> = Vec::new();
        let mut total = 0;
        for entry in list.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let entry = String::from_utf8_lossy(entry);
            let Some((meta, path)) = entry.split_once('\t') else { continue };
            let m: Vec<&str> = meta.split_whitespace().collect();
            if m.len() != 4 || m[1] != "blob" || !(m[0] == "100644" || m[0] == "100755") {
                continue; // links and submodules
            }
            let rel = if sub.is_empty() { path } else { path.strip_prefix(sub).and_then(|p| p.strip_prefix('/')).unwrap_or("") };
            if rel.is_empty() || !kept(rel) {
                continue;
            }
            // Only plain names: nothing may land outside the package's folder.
            let odd = |part: &str| part.is_empty() || part == "." || part == ".." || part.eq_ignore_ascii_case(".git") || part.contains(['\\', ':', '\0']);
            if rel.split('/').any(odd) {
                return Err(format!("it has a file named `{rel}`, which Routine won't write"));
            }
            let size: u64 = m[3].parse().unwrap_or(u64::MAX);
            total += size;
            if size > MAX_FILE {
                return Err(format!("`{rel}` is over {} MB, more than Routine accepts in a package", MAX_FILE >> 20));
            }
            if total > MAX_TOTAL {
                return Err(format!("its files are over {} MB in all, more than Routine accepts in a package", MAX_TOTAL >> 20));
            }
            // Some systems ignore case in names, so `A.rn` and `a.rn` would be one file.
            if wanted.iter().any(|(w, _)| w.eq_ignore_ascii_case(rel)) {
                return Err(format!("it has two files named `{rel}` apart from letter case"));
            }
            wanted.push((rel.to_string(), m[2].to_string()));
        }
        let mut c = self.git();
        let mut child = c
            .arg("-C")
            .arg(mirror)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let ids: String = wanted.iter().map(|(_, id)| format!("{id}\n")).collect();
        let mut stdin = child.stdin.take().unwrap();
        let feed = std::thread::spawn(move || stdin.write_all(ids.as_bytes()));
        let mut out = Vec::new();
        child.stdout.take().unwrap().read_to_end(&mut out).map_err(|e| e.to_string())?;
        let _ = feed.join();
        let _ = child.wait();
        let mut files = Vec::new();
        let mut at = 0;
        for (rel, _) in wanted {
            let head_end = out[at..].iter().position(|b| *b == b'\n').ok_or("git gave a short answer")? + at;
            let head = String::from_utf8_lossy(&out[at..head_end]).to_string();
            let size: usize = head.rsplit(' ').next().and_then(|s| s.parse().ok()).ok_or(format!("git: {head}"))?;
            let body = out.get(head_end + 1..head_end + 1 + size).ok_or("git gave a short answer")?;
            files.push((rel, body.to_vec()));
            at = head_end + 1 + size + 1;
        }
        files.sort();
        Ok(files)
    }
}

fn changed(path: &str, v: &Version) -> String {
    format!(
        "{path} {v} isn't what routine.lock recorded: its files are different. Someone may have changed the tag or the repo; \
         check the package before you trust it. To accept the new files, remove its line from routine.lock and run `routine fetch`"
    )
}

/// Files Routine keeps from a package: code, its routine.mod, and licenses
/// and readmes. Not its tests.
fn kept(rel: &str) -> bool {
    if rel.split('/').rev().skip(1).any(|d| d == "tests") {
        return false;
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let upper = name.to_ascii_uppercase();
    name.ends_with(".rn") || rel == MOD || ["LICENSE", "LICENCE", "COPYING", "README"].iter().any(|p| upper.starts_with(p))
}

/// Limits on what a package may contain, in bytes.
const MAX_FILE: u64 = 8 << 20;
const MAX_TOTAL: u64 = 64 << 20;

/// The hash of a package folder in the cache.
fn hash_folder(dir: &Path) -> std::io::Result<String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, Vec<u8>)>) -> std::io::Result<()> {
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            let path = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if e.file_type()?.is_dir() {
                walk(&e.path(), &path, out)?;
            } else if path != ".hash" {
                out.push((path, std::fs::read(e.path())?));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(dir, "", &mut files)?;
    files.sort();
    Ok(hash(&files))
}

fn hash(files: &[(String, Vec<u8>)]) -> String {
    let mut h = Sha256::default();
    for (rel, bytes) in files {
        h.update(rel.as_bytes());
        h.update(format!("\0{}\0", bytes.len()).as_bytes());
        h.update(bytes);
    }
    format!("sha256-{}", h.hex())
}

// ---------------------------------------------------------------- resolving

/// A package in the build.
#[derive(Clone, Debug)]
pub struct Package {
    pub path: String,
    /// What the packages that need it call it.
    pub name: String,
    /// The first part of the names of its modules inside the compiler.
    pub key: String,
    pub dir: PathBuf,
    /// Its own packages: name -> index.
    pub deps: HashMap<String, usize>,
    /// What it may use.
    pub caps: Vec<Cap>,
    /// Where to change that: "routine.mod line 4".
    pub granted_at: String,
}

#[derive(Debug, Default)]
pub struct Project {
    pub deps: HashMap<String, usize>,
    pub packages: Vec<Package>,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Use only what the lock says.
    Locked,
    /// Look up versions that aren't in the lock.
    Sync,
}

/// What a version became: where it is and its lock line (none for folders).
#[derive(Clone)]
struct Got {
    dir: PathBuf,
    lock: Option<Locked>,
    manifest: Manifest,
}

struct Resolver<'a> {
    ctx: &'a Ctx,
    mode: Mode,
    lock: Vec<Locked>,
    /// Repos found by `locate`, with their tags.
    repos: std::sync::Mutex<HashMap<String, RepoTags>>,
}

impl Resolver<'_> {
    /// Find a version of a package and make sure it is in the cache.
    fn get(&self, path: &str, v: &Version, from: &Manifest) -> Result<Got, String> {
        if let Version::Folder(f) = v {
            let dir = crate::load::canonical(&from.dir.join(f));
            if !dir.is_dir() {
                return Err(format!("{path}: there is no folder {}", dir.display()));
            }
            let manifest = read_manifest(&dir)?.unwrap_or(Manifest { dir: dir.clone(), ..Default::default() });
            return Ok(Got { dir, lock: None, manifest });
        }
        let known = self.lock.iter().find(|e| e.path == path && &e.version == v).cloned();
        let tag = |sub: &str| match v {
            Version::Tag(s) if sub.is_empty() => Some(s.to_string()),
            Version::Tag(s) => Some(format!("{sub}/{s}")),
            _ => None,
        };
        let entry = match known {
            Some(e) => e,
            None if self.mode == Mode::Locked => {
                return Err(format!("routine.lock has no {path} {v}; run `routine fetch`"));
            }
            None => {
                let (repo, sub, tags) = self.repo(path)?;
                let commit = match v {
                    Version::Commit(c) => c.clone(),
                    _ => {
                        let want = tag(&sub).unwrap();
                        match tags.iter().find(|(t, _)| *t == want) {
                            Some((_, c)) => c.clone(),
                            None => {
                                let newest = newest(&tags, &sub, None).map(|s| format!(" (the newest is {s})")).unwrap_or_default();
                                return Err(format!("{path} has no version {v}{newest}"));
                            }
                        }
                    }
                };
                Locked { path: path.into(), repo, sub, version: v.clone(), commit, hash: String::new() }
            }
        };
        let want = (!entry.hash.is_empty()).then_some(entry.hash.as_str());
        let (dir, hash) = self.ctx.download(&entry, tag(&entry.sub).as_deref(), want)?;
        let manifest = read_manifest(&dir)?.unwrap_or(Manifest { dir: dir.clone(), ..Default::default() });
        if let Some(n) = manifest.needs.iter().find(|n| matches!(n.version, Version::Folder(_))) {
            return Err(format!("{path} {v} needs the folder `{}` on its machine, so it can't be used from git", n.version));
        }
        Ok(Got { dir, lock: Some(Locked { hash, ..entry }), manifest })
    }

    fn repo(&self, path: &str) -> Result<RepoTags, String> {
        if let Some(r) = self.repos.lock().unwrap().get(path) {
            return Ok(r.clone());
        }
        let found = match self.lock.iter().find(|e| e.path == path) {
            Some(e) => {
                let tags = self.ctx.tags(&e.repo, false)?;
                (e.repo.clone(), e.sub.clone(), tags)
            }
            None => self.ctx.locate(path)?,
        };
        self.repos.lock().unwrap().insert(path.to_string(), found.clone());
        Ok(found)
    }
}

/// The newest `vX.Y.Z` tag of the folder `sub`, optionally only on one line.
fn newest(tags: &[(String, String)], sub: &str, matching: Option<&dyn Fn(Semver) -> bool>) -> Option<Semver> {
    tags.iter()
        .filter_map(|(t, _)| if sub.is_empty() { Some(t.as_str()) } else { t.strip_prefix(sub)?.strip_prefix('/') })
        .filter_map(Semver::parse)
        .filter(|s| matching.is_none_or(|f| f(*s)))
        .max()
}

/// The version a `need` line asks for; folders become full paths.
fn asked(m: &Manifest, n: &Need) -> Version {
    match &n.version {
        Version::Folder(f) => Version::Folder(crate::load::canonical(&m.dir.join(f)).to_string_lossy().into_owned()),
        v => v.clone(),
    }
}

type Chosen = BTreeMap<String, (Version, String)>;

/// What `walk` found: versions, what to download, and a conflict.
type Walked = (Chosen, Vec<(String, Version)>, Option<String>);

/// One version of each package, starting from the project and following only
/// the versions chosen, until that stops changing. Also what still has to be
/// downloaded, and the first two versions that can't be mixed.
fn walk(root: &Manifest, got: &HashMap<(String, Version), Got>) -> Result<Walked, String> {
    let mut chosen = Chosen::new();
    for _ in 0..200 {
        let mut next = Chosen::new();
        let mut conflict = None;
        let mut missing = Vec::new();
        let mut add = |n: &Need, v: Version, who: &str| match next.get(&n.path) {
            None => {
                next.insert(n.path.clone(), (v, who.to_string()));
            }
            Some((old, _)) if *old == v => {}
            Some((Version::Folder(_), _)) if !matches!(v, Version::Folder(_)) => {} // a folder wins: someone is working on it
            Some((old, other)) => {
                let other = other.clone();
                match (old, &v) {
                    (Version::Tag(_), Version::Folder(_)) => {
                        next.insert(n.path.clone(), (v, who.to_string()));
                    }
                    (Version::Tag(a), Version::Tag(b)) if a.line() == b.line() => {
                        if b > a {
                            next.insert(n.path.clone(), (v, who.to_string()));
                        }
                    }
                    (Version::Tag(a), Version::Tag(b)) => {
                        conflict.get_or_insert(format!(
                            "{} is needed at {a} by {other} and at {b} by {who}; versions {} and {} can't be mixed",
                            n.path,
                            a.line_name(),
                            b.line_name()
                        ));
                        if b > a {
                            next.insert(n.path.clone(), (v, who.to_string()));
                        }
                    }
                    _ => {
                        conflict.get_or_insert(format!("{} is needed at {old} by {other} and at {v} by {who}; use one", n.path));
                    }
                }
            }
        };
        for n in &root.needs {
            if root.package.as_deref() == Some(n.path.as_str()) {
                return Err(format!("{MOD} line {}: this project can't need itself", n.line));
            }
            add(n, asked(root, n), "this project");
        }
        for (p, (v, _)) in &chosen {
            match got.get(&(p.clone(), v.clone())) {
                Some(g) => {
                    for n in &g.manifest.needs {
                        if n.path == *p {
                            return Err(format!("{p} needs itself in its routine.mod"));
                        }
                        add(n, asked(&g.manifest, n), &format!("{p} {v}"));
                    }
                }
                None => missing.push((p.clone(), v.clone())),
            }
        }
        if !missing.is_empty() || next == chosen {
            return Ok((next, missing, conflict));
        }
        chosen = next;
    }
    Err("the versions that packages need keep changing; pick versions in routine.mod by hand".into())
}

/// Pick a version of every package (SPEC 2a: the highest anyone asks for,
/// counting only the versions in the build), download them, and work out
/// their names and grants.
fn resolve(ctx: &Ctx, root: &Manifest, lock: Vec<Locked>, mode: Mode) -> Result<(Project, Vec<Locked>), String> {
    let r = Resolver { ctx, mode, lock, repos: Default::default() };
    let mut got: HashMap<(String, Version), Got> = HashMap::new();
    let chosen = loop {
        let (chosen, missing, conflict) = walk(root, &got)?;
        if missing.is_empty() {
            if let Some(e) = conflict {
                return Err(e);
            }
            break chosen;
        }
        // Everything newly needed, all at once.
        let results: Vec<Result<Got, String>> = std::thread::scope(|s| {
            let jobs: Vec<_> = missing.iter().map(|(p, v)| s.spawn(|| r.get(p, v, &Manifest::default()))).collect();
            jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Err("a download stopped".into()))).collect()
        });
        for (k, res) in missing.into_iter().zip(results) {
            got.insert(k, res?);
        }
    };
    let pick = |p: &str| &got[&(p.to_string(), chosen[p].0.clone())];

    // Names inside the compiler: packages the project needs keep their names
    // (load.rs makes sure no module of the program has them). Others get one
    // that no Routine name can be.
    let paths: Vec<String> = chosen.keys().cloned().collect();
    let index: HashMap<&str, usize> = paths.iter().enumerate().map(|(i, p)| (p.as_str(), i)).collect();
    let mut keys: Vec<String> = vec![String::new(); paths.len()];
    for n in &root.needs {
        keys[index[n.path.as_str()]] = n.name.clone();
    }
    let mut taken: HashSet<String> = keys.iter().cloned().collect();
    for (i, p) in paths.iter().enumerate() {
        if keys[i].is_empty() {
            let base = p.rsplit('/').next().unwrap().replace(|c: char| !c.is_ascii_alphanumeric(), "_");
            let mut k = format!("{base}~");
            let mut n = 2;
            while taken.contains(&k) {
                k = format!("{base}~{n}");
                n += 1;
            }
            taken.insert(k.clone());
            keys[i] = k;
        }
    }

    // Grants, from the project down: a `need` line counts only if whoever
    // wrote it has what it grants. So a package can't grant itself, or
    // another package, more than the project gave it.
    let all = vec![Cap { kind: CapKind::All, pattern: None }];
    let mut users: Vec<(&Manifest, Option<usize>)> = vec![(root, None)];
    users.extend(paths.iter().enumerate().map(|(i, p)| (&pick(p).manifest, Some(i))));
    let mut caps: Vec<Vec<Cap>> = vec![Vec::new(); paths.len()];
    loop {
        let mut more = false;
        for (m, user) in &users {
            let have = user.map_or(all.clone(), |u| caps[u].clone());
            for n in m.needs.iter().filter(|n| caps_cover_all(&have, &n.caps)) {
                let j = index[n.path.as_str()];
                let wider = normalize_caps(caps[j].iter().chain(&n.caps).cloned().collect());
                if wider != caps[j] {
                    caps[j] = wider;
                    more = true;
                }
            }
        }
        if !more {
            break;
        }
    }
    let file = |user: Option<usize>| match user {
        None => MOD.to_string(),
        Some(u) => format!("the routine.mod of {}", paths[u]),
    };
    let mut granted_at: Vec<String> = vec![String::new(); paths.len()];
    for (m, user) in &users {
        let have = user.map_or(all.clone(), |u| caps[u].clone());
        for n in &m.needs {
            let j = index[n.path.as_str()];
            if !caps_cover_all(&have, &n.caps) {
                return Err(format!(
                    "{} line {}: {} grants {} `{}`, but may only use {} itself",
                    file(*user),
                    n.line,
                    user.map_or("this project", |u| paths[u].as_str()),
                    n.path,
                    caps_to_string(&n.caps),
                    if have.is_empty() { "nothing".to_string() } else { format!("`{}`", caps_to_string(&have)) }
                ));
            }
            if granted_at[j].is_empty() || user.is_none() {
                granted_at[j] = format!("{} line {}", file(*user), n.line);
            }
        }
    }

    let mut packages = Vec::new();
    let mut lock = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        let g = pick(p);
        let deps = g.manifest.needs.iter().map(|n| (n.name.clone(), index[n.path.as_str()])).collect();
        lock.extend(g.lock.clone());
        packages.push(Package {
            path: p.clone(),
            name: users.iter().flat_map(|(m, _)| &m.needs).find(|n| n.path == *p).map_or_else(|| keys[i].clone(), |n| n.name.clone()),
            key: keys[i].clone(),
            dir: g.dir.clone(),
            deps,
            caps: caps[i].clone(),
            granted_at: granted_at[i].clone(),
        });
    }
    let deps = root.needs.iter().map(|n| (n.name.clone(), index[n.path.as_str()])).collect();
    lock.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((Project { deps, packages }, lock))
}

fn read_lock(dir: &Path) -> Result<(Vec<Locked>, Option<String>), String> {
    match std::fs::read_to_string(dir.join(LOCK)) {
        Ok(text) => Ok((parse_lock(&text)?, Some(text))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((Vec::new(), None)),
        Err(e) => Err(format!("cannot read {}: {e}", dir.join(LOCK).display())),
    }
}

/// The packages of the project in `dir`, for a build. Downloads what the lock
/// has but the cache doesn't; never changes the lock.
pub fn open(ctx: &Ctx, dir: &Path) -> Result<Project, String> {
    let Some(root) = read_manifest(dir)? else { return Ok(Project::default()) };
    let (lock, text) = read_lock(dir)?;
    let (project, wanted) = resolve(ctx, &root, lock.clone(), Mode::Locked).map_err(|e| {
        if text.is_none() && e.contains("routine.lock has no") { "there is no routine.lock yet; run `routine fetch`".to_string() } else { e }
    })?;
    let pairs = |l: &[Locked]| {
        let mut v: Vec<(String, String)> = l.iter().map(|e| (e.path.clone(), e.version.to_string())).collect();
        v.sort();
        v
    };
    if pairs(&wanted) != pairs(&lock) {
        return Err("routine.mod and routine.lock don't agree; run `routine fetch`".into());
    }
    Ok(project)
}

/// Bring the lock in line with routine.mod and download what's missing.
/// Returns what changed, as lines to show.
pub fn sync(ctx: &Ctx, dir: &Path, locked: bool) -> Result<Vec<String>, String> {
    let root = read_manifest(dir)?.ok_or_else(no_project)?;
    let (old, text) = read_lock(dir)?;
    let (_, new) = resolve(ctx, &root, old.clone(), Mode::Sync)?;
    let mut said = Vec::new();
    for e in &new {
        match old.iter().find(|o| o.path == e.path) {
            None => said.push(format!("+ {} {}", e.path, e.version)),
            Some(o) if o.version != e.version => said.push(format!("  {} {} -> {}", e.path, o.version, e.version)),
            _ => {}
        }
    }
    for o in old.iter().filter(|o| !new.iter().any(|e| e.path == o.path)) {
        said.push(format!("- {} {}", o.path, o.version));
    }
    let wanted = lock_text(&new);
    let empty = new.is_empty() && text.is_none();
    if text.as_deref() != Some(wanted.as_str()) && !empty {
        if locked {
            return Err("routine.lock would change; run `routine fetch` and commit routine.lock".into());
        }
        std::fs::write(dir.join(LOCK), wanted).map_err(|e| format!("cannot write {LOCK}: {e}"))?;
    }
    Ok(said)
}

fn no_project() -> String {
    "there is no routine.mod here or in a folder above; run `routine init`".into()
}

// ---------------------------------------------------------------- commands

/// The project that the current folder is in.
pub fn here() -> Result<PathBuf, String> {
    find_project(Path::new(".")).ok_or_else(no_project)
}

/// Change routine.mod with `edit`, sync, and put it back if that fails.
fn change(ctx: &Ctx, dir: &Path, edit: impl FnOnce(&str) -> Result<String, String>) -> Result<Vec<String>, String> {
    let file = dir.join(MOD);
    let before = std::fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let after = edit(&before)?;
    parse_manifest(&after, dir).map_err(|(n, e)| format!("routine.mod line {n}: {e}"))?;
    std::fs::write(&file, &after).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    sync(ctx, dir, false).inspect_err(|_| {
        let _ = std::fs::write(&file, &before);
    })
}

/// The `need` line for `path` (or with that name), by index.
fn need_line(text: &str, dir: &Path, which: impl Fn(&Need) -> bool) -> Option<(usize, Need)> {
    let m = parse_manifest(text, dir).ok()?;
    m.needs.into_iter().find(which).map(|n| (n.line - 1, n))
}

/// Put `version` in a `need` line, keeping the rest of it.
fn with_version(line: &str, version: &str) -> String {
    let b = line.as_bytes();
    let (mut spans, mut i) = (Vec::new(), 0);
    while spans.len() < 3 && i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let s = i;
        while i < b.len() && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        if s < i {
            spans.push((s, i));
        }
    }
    match spans.get(2) {
        Some(&(s, e)) => format!("{}{version}{}", &line[..s], &line[e..]),
        None => line.to_string(),
    }
}

fn set_lines(text: &str, f: impl FnOnce(&mut Vec<String>)) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    f(&mut lines);
    lines.join("\n") + "\n"
}

/// `routine add <path>[@version] [as <name>]`
pub fn add(ctx: &Ctx, dir: &Path, args: &[String]) -> Result<Vec<String>, String> {
    let dir = dir.to_path_buf();
    let (spec, name) = match args {
        [s] => (s, None),
        [s, a, n] if a == "as" => (s, Some(n.clone())),
        _ => return Err("usage: routine add <path>[@version] [as <name>]".into()),
    };
    let (path, asked) = spec.split_once('@').map(|(p, v)| (p, Some(v))).unwrap_or((spec, None));
    let path = path.trim_end_matches('/').trim_start_matches("https://").trim_end_matches(".git");
    check_path(path)?;
    let v = match asked {
        Some(v) if v.starts_with('.') || v.starts_with('/') || is_commit(v) || Semver::parse(v).is_some() => v.to_string(),
        _ => {
            let r = Resolver { ctx, mode: Mode::Sync, lock: read_lock(&dir)?.0, repos: Default::default() };
            let (repo, sub, tags) = r.repo(path)?;
            match asked.filter(|a| *a != "latest") {
                None => newest(&tags, &sub, None).map(|s| s.to_string()).ok_or_else(|| format!("{path} has no versions yet (tags like `v1.0.0`); add it at a commit with `@<commit>` or `@main`"))?,
                Some(a) if a.starts_with('v') && a[1..].split('.').all(|x| x.parse::<u64>().is_ok()) && a.split('.').count() < 3 => {
                    let nums: Vec<u64> = a[1..].split('.').filter_map(|x| x.parse().ok()).collect();
                    let fits = |s: Semver| s.0 == nums[0] && nums.get(1).is_none_or(|m| s.1 == *m);
                    newest(&tags, &sub, Some(&fits)).map(|s| s.to_string()).ok_or_else(|| format!("{path} has no version {a}.x"))?
                }
                Some(branch) => {
                    let out = ctx.run(&["ls-remote", &Ctx::url(&repo), &format!("refs/heads/{branch}")], None, false)?;
                    let line = String::from_utf8_lossy(&out).lines().next().map(str::to_string);
                    let commit = line.and_then(|l| l.split('\t').next().map(str::to_string));
                    commit.filter(|c| is_commit(c)).ok_or_else(|| format!("{path} has no version or branch `{branch}`"))?
                }
            }
        }
    };
    change(ctx, &dir, |text| {
        if let Some((i, n)) = need_line(text, &dir, |n| n.path == path) {
            if name.as_ref().is_some_and(|x| *x != n.name) {
                return Err(format!("{path} is already in routine.mod, called `{}`; change its name there", n.name));
            }
            return Ok(set_lines(text, |l| l[i] = with_version(&l[i], &v)));
        }
        let last = path.rsplit('/').next().unwrap_or(path);
        let name = name.clone().or_else(|| (!is_name(last)).then(|| last.replace(|c: char| !c.is_ascii_alphanumeric(), "_")));
        let alias = name.map(|n| format!(" as {n}")).unwrap_or_default();
        Ok(format!("{}{}need {path} {v}{alias}\n", text, if text.is_empty() || text.ends_with('\n') { "" } else { "\n" }))
    })
}

/// `routine remove <name or path>`
pub fn remove(ctx: &Ctx, dir: &Path, what: &str) -> Result<Vec<String>, String> {
    let dir = dir.to_path_buf();
    change(ctx, &dir, |text| {
        let (i, _) = need_line(text, &dir, |n| n.name == what || n.path == what).ok_or_else(|| format!("routine.mod has no package `{what}`"))?;
        Ok(set_lines(text, |l| {
            l.remove(i);
        }))
    })
}

/// `routine update [name]`
pub fn update(ctx: &Ctx, dir: &Path, only: Option<&str>) -> Result<Vec<String>, String> {
    let dir = dir.to_path_buf();
    let text = std::fs::read_to_string(dir.join(MOD)).map_err(|e| e.to_string())?;
    let m = parse_manifest(&text, &dir).map_err(|(n, e)| format!("routine.mod line {n}: {e}"))?;
    if let Some(o) = only.filter(|o| !m.needs.iter().any(|n| n.name == *o || n.path == *o)) {
        return Err(format!("routine.mod has no package `{o}`"));
    }
    let r = Resolver { ctx, mode: Mode::Sync, lock: read_lock(&dir)?.0, repos: Default::default() };
    let picked: Vec<&Need> = m.needs.iter().filter(|n| only.is_none_or(|o| n.name == o || n.path == o)).collect();
    let newer: Vec<Result<Option<(usize, String)>, String>> = std::thread::scope(|s| {
        let jobs: Vec<_> = picked
            .iter()
            .map(|n| {
                let r = &r;
                s.spawn(move || {
                    let Version::Tag(cur) = n.version else { return Ok(None) };
                    let (_, sub, tags) = r.repo(&n.path)?;
                    let same = |s: Semver| s.line() == cur.line();
                    Ok(newest(&tags, &sub, Some(&same)).filter(|s| *s > cur).map(|s| (n.line - 1, s.to_string())))
                })
            })
            .collect();
        jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Err("stopped".into()))).collect()
    });
    let mut edits = Vec::new();
    for x in newer {
        edits.extend(x?);
    }
    change(ctx, &dir, |text| Ok(set_lines(text, |l| edits.iter().for_each(|(i, v)| l[*i] = with_version(&l[*i], v)))))
}

/// `routine init [folder]`: returns what it did to which files.
pub fn init(at: &Path) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(at).map_err(|e| format!("cannot make {}: {e}", at.display()))?;
    if at.join(MOD).exists() {
        return Err(format!("{} already has a routine.mod", at.display()));
    }
    let full = crate::load::canonical(at);
    let folder = full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "app".into());
    let remote = Command::new("git").arg("-C").arg(at).args(["remote", "get-url", "origin"]).stderr(Stdio::null()).output().ok();
    let remote = remote.filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let package = remote.as_deref().and_then(from_remote);
    let head = match package {
        Some(p) => format!("package {p}\n"),
        None => format!("# package github.com/<you>/{folder}\n"),
    };
    let mut made = Vec::new();
    let mut write = |name: &str, text: &str| -> Result<(), String> {
        let p = at.join(name);
        if p.exists() {
            return Ok(());
        }
        std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&p, text).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
        made.push(format!("created {name}"));
        Ok(())
    };
    write(MOD, &format!("{head}\n# Packages, like:\n# need github.com/owner/repo v1.0.0\n"))?;
    write("main.rn", &format!("mod main\n\nimport std.io\n\nrn main {{\n    io.out(\"Hello from {}\")\n}}\n", folder.replace(['"', '$', '\\'], "")))?;
    write("tests/sum.rn", "# expect-output:\n# 4\nmod main\n\nimport std.io\n\nrn main {\n    io.out(\"${2 + 2}\")\n}\n")?;
    let ignore = at.join(".gitignore");
    let old = std::fs::read_to_string(&ignore).unwrap_or_default();
    if !old.lines().any(|l| l.trim() == "build/" || l.trim() == "build") {
        let sep = if old.is_empty() || old.ends_with('\n') { "" } else { "\n" };
        std::fs::write(&ignore, format!("{old}{sep}build/\n")).map_err(|e| e.to_string())?;
        made.push(format!("{} .gitignore", if old.is_empty() { "created" } else { "updated" }));
    }
    Ok(made)
}

/// `git@github.com:acme/x.git` or `https://github.com/acme/x.git` -> `github.com/acme/x`.
pub fn from_remote(url: &str) -> Option<String> {
    let (scheme, rest) = match url.trim().split_once("://") {
        Some((_, r)) => (true, r),
        None => (false, url.trim()),
    };
    let rest = match rest.split_once('@') {
        Some((user, r)) if !user.contains('/') => r,
        _ => rest,
    };
    let (host, path) = if scheme { rest.split_once('/')? } else { rest.split_once(':')? };
    let host = host.split(':').next()?.to_lowercase();
    let path = format!("{host}/{}", path.trim_matches('/').trim_end_matches(".git"));
    check_path(&path).ok().map(|_| path)
}

#[cfg(test)]
mod tests;
