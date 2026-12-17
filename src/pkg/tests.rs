//! Packages, with git repos on disk standing in for github.com and others:
//! git's `url.<base>.insteadOf` sends `https://example.test/...` to them.

use super::*;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn versions() {
    assert_eq!(Semver::parse("v1.2.3"), Some(Semver(1, 2, 3)));
    for bad in ["1.2.3", "v1.2", "v01.2.3", "v1.2.3-rc1", "v1.2.3.4", "v", "vx.1.2"] {
        assert_eq!(Semver::parse(bad), None, "{bad}");
    }
    assert!(Semver(1, 10, 0) > Semver(1, 9, 0));
    assert_eq!(Semver(1, 4, 0).line(), Semver(1, 0, 9).line());
    assert_ne!(Semver(0, 3, 0).line(), Semver(0, 4, 0).line());
    assert_eq!(Semver(0, 3, 1).line(), Semver(0, 3, 9).line());
}

#[test]
fn manifests() {
    let dir = Path::new("/p");
    let m = parse_manifest(
        "# hi\npackage github.com/acme/app\n\nneed github.com/acme/shared v1.4.2\nneed gitlab.com/team/json-x v0.3.0  as jsonx  uses net(\"api.team.io:443\"), fs.read(\"./x\")  # why\nneed git.acme.internal/g/sub/tools ../tools\nneed bitbucket.org/o/r 0123456789abcdef0123456789abcdef01234567\n",
        dir,
    )
    .unwrap();
    assert_eq!(m.package.as_deref(), Some("github.com/acme/app"));
    let names: Vec<_> = m.needs.iter().map(|n| (n.name.as_str(), n.version.to_string(), n.line)).collect();
    assert_eq!(
        names,
        [
            ("shared", "v1.4.2".into(), 4),
            ("jsonx", "v0.3.0".into(), 5),
            ("tools", "../tools".into(), 6),
            ("r", "0123456789abcdef0123456789abcdef01234567".into(), 7)
        ]
    );
    assert_eq!(caps_to_string(&m.needs[1].caps), "fs.read(\"./x\"), net(\"api.team.io:443\")");
    assert!(m.needs[0].caps.is_empty());

    let err = |text: &str| parse_manifest(text, dir).unwrap_err();
    assert_eq!(err("need github.com/a/b 1.2").1, "`1.2` isn't a version; write a tag like `v1.2.0`, a full 40-character commit hash, or a folder like `../shared`");
    assert!(err("need github.com/a/json-x v1.0.0").1.contains("add `as <name>`"));
    assert!(err("need github.com/a/net v1.0.0").1.contains("standard module"));
    assert!(err("need github.com/a/if v1.0.0").1.contains("can't be a name"));
    assert!(err("need github.com/a/b v1.0.0\nneed gitlab.com/c/b v1.0.0").1.contains("two packages are called `b`"));
    assert_eq!(err("need github.com/a/b v1.0.0\nneed github.com/a/b v1.1.0").0, 2);
    assert!(err("need github.com/a v1.0.0").1.contains("isn't a package path"));
    assert!(err("need GitHub.com/a/b v1.0.0").1.contains("isn't a package path"));
    assert!(err("need github.com/a/../b v1.0.0").1.contains("isn't a package path"));
    assert!(err("need github.com/a/b v1.0.0 uses").1.contains("`uses` needs"));
    assert!(err("need github.com/a/b v1.0.0 uses nets").1.contains("capability"));
    assert!(err("need github.com/a/b v1.0.0 pls").1.contains("expected `as` or `uses`"));
    assert!(err("requires github.com/a/b v1.0.0").1.contains("expected `package` or `need`"));
}

#[test]
fn remotes() {
    for (url, path) in [
        ("git@github.com:acme/x.git", "github.com/acme/x"),
        ("https://github.com/acme/x.git", "github.com/acme/x"),
        ("https://user@gitlab.com/g/sub/x", "gitlab.com/g/sub/x"),
        ("ssh://git@bitbucket.org:22/o/r.git", "bitbucket.org/o/r"),
        ("https://GitHub.com/Acme/X/", "github.com/Acme/X"),
    ] {
        assert_eq!(from_remote(url).as_deref(), Some(path), "{url}");
    }
    assert_eq!(from_remote("/some/folder"), None);
    assert_eq!(with_version("need  a/b/c   v1.0.0  as x  # hi", "v1.2.0"), "need  a/b/c   v1.2.0  as x  # hi");
    assert_eq!(with_version("need a/b/c ../c", "v2.0.0"), "need a/b/c v2.0.0");
}

/// Repos under `<base>/remote/example.test/...`, a cache and a project.
struct World {
    base: PathBuf,
    ctx: Ctx,
    project: PathBuf,
}

fn sh(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl World {
    fn new(id: &str) -> World {
        let base = std::env::temp_dir().join(format!("routine-pkg-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let project = base.join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let mut ctx = Ctx::new(base.join("cache"));
        ctx.git_config = vec![format!("url.file://{}/remote/.insteadOf=https://", base.display()), "protocol.file.allow=always".into()];
        World { base, ctx, project }
    }

    /// Commit `files` to the repo `example.test/acme/<name>` and tag it.
    fn publish(&self, name: &str, tag: &str, files: &[(&str, &str)]) -> String {
        let repo = self.base.join("remote/example.test/acme").join(name);
        if !repo.join(".git").exists() {
            std::fs::create_dir_all(&repo).unwrap();
            sh(&repo, &["init", "-q", "-b", "main"]);
            sh(&repo, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        }
        for (f, text) in files {
            let p = repo.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        sh(&repo, &["add", "-A"]);
        sh(&repo, &["commit", "-q", "--allow-empty", "-m", if tag.is_empty() { "work" } else { tag }]);
        if !tag.is_empty() {
            sh(&repo, &["tag", "-a", "-m", tag, tag]);
        }
        sh(&repo, &["rev-parse", "HEAD"])
    }

    fn mod_file(&self, text: &str) {
        std::fs::write(self.project.join(MOD), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.project.join(name)).unwrap_or_default()
    }

    fn add(&self, args: &[&str]) -> Result<Vec<String>, String> {
        add(&self.ctx, &self.project, &s(args))
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // Cached files are read-only; folders aren't, so this works.
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

const SHARED: &str = "mod shared\n\npub rn hi <- str {\n    return \"hi\"\n}\n";

#[test]
fn add_update_remove() {
    let w = World::new("flow");
    w.mod_file("package example.test/acme/app\n");
    let util1 = w.publish("util", "v0.1.0", &[("util.rn", "mod util\n")]);
    w.publish("util", "v0.1.1", &[("util.rn", "mod util\n# 0.1.1\n")]);
    w.publish("shared", "v1.0.0", &[("shared.rn", SHARED)]);
    w.publish(
        "shared",
        "v1.1.0",
        &[
            ("routine.mod", "need example.test/acme/util v0.1.0\n"),
            ("tests/t.rn", "x"),
            ("notes.txt", "x"),
            ("LICENSE-MIT", "mit"),
            ("money/money.rn", "mod money\n"),
        ],
    );
    w.publish("shared", "v2.0.0", &[("shared.rn", "mod shared\n# v2\n")]);

    // The newest v1, and what it needs.
    assert_eq!(w.add(&["example.test/acme/shared@v1"]).unwrap(), ["+ example.test/acme/shared v1.1.0", "+ example.test/acme/util v0.1.0"]);
    assert!(w.read(MOD).ends_with("need example.test/acme/shared v1.1.0\n"), "{}", w.read(MOD));
    let lock = w.read(LOCK);
    assert!(lock.contains(&format!("example.test/acme/util v0.1.0 {util1} sha256-")), "{lock}");
    let p = open(&w.ctx, &w.project).unwrap();
    let shared = &p.packages[p.deps["shared"]];
    let mut files: Vec<String> = walk(&shared.dir);
    files.sort();
    assert_eq!(files, ["LICENSE-MIT", "money/money.rn", "routine.mod", "shared.rn"]);
    assert_eq!(shared.key, "shared");
    assert_eq!(p.packages[shared.deps["util"]].key, "util~");

    // Asking for a newer util than shared does wins; a different MAJOR can't mix.
    assert_eq!(w.add(&["example.test/acme/util@v0.1.1"]).unwrap(), ["  example.test/acme/util v0.1.0 -> v0.1.1"]);
    let before = w.read(MOD);
    w.publish("util", "v0.2.0", &[]);
    let e = w.add(&["example.test/acme/util@v0.2.0"]).unwrap_err();
    assert!(e.contains("is needed at v0.2.0 by this project and at v0.1.0 by example.test/acme/shared v1.1.0; versions v0.2 and v0.1 can't be mixed"), "{e}");
    assert_eq!(w.read(MOD), before, "a failed add leaves routine.mod as it was");

    // update stays on the same MAJOR.
    w.publish("shared", "v1.2.0", &[]);
    assert_eq!(update(&w.ctx, &w.project, None).unwrap(), ["  example.test/acme/shared v1.1.0 -> v1.2.0"]);
    assert_eq!(update(&w.ctx, &w.project, Some("shared")).unwrap(), Vec::<String>::new());

    // fetch --locked fails if the lock would change.
    let lock = w.read(LOCK);
    w.mod_file(&w.read(MOD).replace("v1.2.0", "v1.0.0"));
    assert!(open(&w.ctx, &w.project).unwrap_err().contains("run `routine fetch`"));
    assert!(sync(&w.ctx, &w.project, true).unwrap_err().contains("routine.lock would change"));
    assert_eq!(w.read(LOCK), lock);
    sync(&w.ctx, &w.project, false).unwrap();
    assert!(open(&w.ctx, &w.project).is_ok());

    // remove takes what only it needed with it.
    assert_eq!(remove(&w.ctx, &w.project, "shared").unwrap(), ["- example.test/acme/shared v1.0.0"]);
    assert_eq!(remove(&w.ctx, &w.project, "util").unwrap(), ["- example.test/acme/util v0.1.1"]);
    assert_eq!(w.read(LOCK).lines().count(), 1);
    assert!(remove(&w.ctx, &w.project, "util").unwrap_err().contains("no package `util`"));
}

fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.path().is_dir() {
            out.extend(walk(&e.path()).into_iter().map(|f| format!("{name}/{f}")));
        } else if name != ".hash" {
            out.push(name);
        }
    }
    out
}

#[test]
fn hashes_are_checked() {
    let w = World::new("hash");
    w.mod_file("");
    w.publish("shared", "v1.0.0", &[("shared.rn", SHARED)]);
    w.add(&["example.test/acme/shared"]).unwrap();
    let lock = w.read(LOCK);
    let hash = lock.split_whitespace().last().unwrap().to_string();
    let wrong = format!("sha256-{}", "0".repeat(64));
    std::fs::write(w.project.join(LOCK), lock.replace(&hash, &wrong)).unwrap();
    // In the cache already, and freshly downloaded: both are checked.
    assert!(open(&w.ctx, &w.project).unwrap_err().contains("isn't what routine.lock recorded"));
    std::fs::remove_dir_all(w.ctx.cache.join("pkg")).unwrap();
    assert!(open(&w.ctx, &w.project).unwrap_err().contains("isn't what routine.lock recorded"));
    // A build downloads what's missing, at the locked commit, even after the
    // tag has moved.
    std::fs::write(w.project.join(LOCK), &lock).unwrap();
    let repo = w.base.join("remote/example.test/acme/shared");
    std::fs::write(repo.join("shared.rn"), "mod shared\n# changed\n").unwrap();
    sh(&repo, &["commit", "-qam", "moved"]);
    sh(&repo, &["tag", "-f", "-a", "-m", "moved", "v1.0.0"]);
    let p = open(&w.ctx, &w.project).unwrap();
    assert_eq!(std::fs::read_to_string(p.packages[0].dir.join("shared.rn")).unwrap(), SHARED);
    // Cached files are read-only.
    assert!(std::fs::metadata(p.packages[0].dir.join("shared.rn")).unwrap().permissions().readonly());
}

#[test]
fn folders_commits_and_branches() {
    let w = World::new("mono");
    w.mod_file("");
    w.publish("platform", "", &[("README.md", "x"), ("queue/queue.rn", "mod queue\n"), ("billing/billing.rn", "mod billing\n")]);
    sh(&w.base.join("remote/example.test/acme/platform"), &["tag", "-a", "-m", "q", "queue/v1.0.0"]);
    w.add(&["example.test/acme/platform/queue"]).unwrap();
    assert!(w.read(LOCK).contains("example.test/acme/platform//queue v1.0.0 "), "{}", w.read(LOCK));
    let p = open(&w.ctx, &w.project).unwrap();
    assert_eq!(walk(&p.packages[0].dir), ["queue.rn"]);
    let e = w.add(&["example.test/acme/platform/billing"]).unwrap_err();
    assert!(e.contains("has no versions yet"), "{e}");
    // A branch becomes the commit it is at.
    let head = sh(&w.base.join("remote/example.test/acme/platform"), &["rev-parse", "HEAD"]);
    w.add(&["example.test/acme/platform/billing@main"]).unwrap();
    assert!(w.read(MOD).contains(&format!("need example.test/acme/platform/billing {head}\n")));
    let e = w.add(&["example.test/acme/platform/queue@v1.5.0"]).unwrap_err();
    assert!(e.contains("has no version v1.5.0 (the newest is v1.0.0)"), "{e}");
    let e = w.add(&["example.test/acme/nothere"]).unwrap_err();
    assert!(e.contains("can't reach `example.test/acme/nothere`"), "{e}");
    let e = w.add(&["example.test/acme/json-x", "as", "if"]).unwrap_err();
    assert!(e.contains("can't reach") || e.contains("can't be a name"), "{e}");
}

#[test]
fn starting_a_project() {
    let base = std::env::temp_dir().join(format!("routine-init-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    sh(&base, &["init", "-q"]);
    sh(&base, &["remote", "add", "origin", "git@github.com:acme/billing.git"]);
    assert_eq!(init(&base).unwrap(), ["created routine.mod", "created main.rn", "created tests/sum.rn", "created .gitignore"]);
    assert!(std::fs::read_to_string(base.join(MOD)).unwrap().starts_with("package github.com/acme/billing\n"));
    assert!(init(&base).unwrap_err().contains("already has a routine.mod"));
    let _ = std::fs::remove_dir_all(&base);
}

/// From the review of packages: each of these got past the first version.
#[test]
fn no_file_lands_outside_the_package() {
    let w = World::new("dots");
    w.mod_file("");
    w.publish("evil", "", &[("evil.rn", "mod evil\n")]);
    let repo = w.base.join("remote/example.test/acme/evil");
    // A tree with an entry named `..`, made by hand: git itself won't.
    let blob = sh(&repo, &["hash-object", "-w", "evil.rn"]);
    let mk = |input: &str| {
        let mut c = Command::new("git").arg("-C").arg(&repo).args(["mktree", "--missing"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        String::from_utf8(c.wait_with_output().unwrap().stdout).unwrap().trim().to_string()
    };
    let inner = mk(&format!("100644 blob {blob}\tmain.rn\n"));
    let top = mk(&format!("040000 tree {inner}\t..\n100644 blob {blob}\tevil.rn\n"));
    let commit = sh(&repo, &["commit-tree", &top, "-m", "dots"]);
    sh(&repo, &["tag", "v1.0.0", &commit]);
    let e = w.add(&["example.test/acme/evil"]).unwrap_err();
    assert!(e.contains("has a file named `../main.rn`, which Routine won't write"), "{e}");
    assert!(!w.ctx.cache.join("pkg/example.test/acme/main.rn").exists());
}

#[test]
fn packages_cant_grant_themselves() {
    let w = World::new("self");
    w.mod_file("");
    w.publish("a", "v1.0.0", &[("a.rn", "mod a\n"), ("routine.mod", "need example.test/acme/b v1.0.0 uses proc\n")]);
    w.publish("b", "v1.0.0", &[("b.rn", "mod b\n"), ("routine.mod", "need example.test/acme/a v1.0.0 uses proc\n")]);
    let e = w.add(&["example.test/acme/a"]).unwrap_err();
    assert!(e.contains("grants example.test/acme/b `proc`, but may only use nothing itself"), "{e}");
    w.publish("c", "v1.0.0", &[("c.rn", "mod c\n"), ("routine.mod", "need example.test/acme/c v1.0.0 uses all\n")]);
    let e = w.add(&["example.test/acme/c"]).unwrap_err();
    assert!(e.contains("needs itself"), "{e}");
    // Granted by the project, passed on: fine.
    w.mod_file("need example.test/acme/a v1.0.0 uses proc\n");
    sync(&w.ctx, &w.project, false).unwrap();
    let p = open(&w.ctx, &w.project).unwrap();
    assert!(p.packages.iter().all(|k| caps_to_string(&k.caps) == "proc"));
}

#[test]
fn old_versions_need_nothing() {
    let w = World::new("stale");
    w.mod_file("");
    w.publish("y", "v1.0.0", &[("y.rn", "mod y\n")]);
    w.publish("y", "v2.0.0", &[]);
    w.publish("x", "v1.1.0", &[("x.rn", "mod x\n"), ("routine.mod", "need example.test/acme/y v2.0.0\n")]);
    w.publish("a", "v1.0.0", &[("a.rn", "mod a\n"), ("routine.mod", "need example.test/acme/x v1.1.0\n")]);
    w.publish("a", "v1.1.0", &[("routine.mod", "")]);
    w.publish("b", "v1.0.0", &[("b.rn", "mod b\n"), ("routine.mod", "need example.test/acme/a v1.1.0\n")]);
    w.mod_file("need example.test/acme/a v1.0.0\nneed example.test/acme/b v1.0.0\nneed example.test/acme/y v1.0.0\n");
    sync(&w.ctx, &w.project, false).unwrap();
    let lock = w.read(LOCK);
    assert!(!lock.contains("acme/x"), "{lock}");
    assert!(lock.contains("acme/a v1.1.0"), "{lock}");
}

#[test]
fn the_cache_is_checked_by_fetch() {
    let w = World::new("cache");
    w.mod_file("");
    // Dotted names, fetched together.
    for n in ["lib.a", "lib.b", "lib.c"] {
        w.publish(n, "v1.0.0", &[(&format!("{n}.rn"), &format!("mod x\n# {n}\n"))]);
    }
    w.mod_file("need example.test/acme/lib.a v1.0.0 as a\nneed example.test/acme/lib.b v1.0.0 as b\nneed example.test/acme/lib.c v1.0.0 as c\n");
    sync(&w.ctx, &w.project, false).unwrap();
    let p = open(&w.ctx, &w.project).unwrap();
    for k in &p.packages {
        let name = k.path.rsplit('/').next().unwrap();
        assert_eq!(walk(&k.dir), [format!("{name}.rn")]);
    }
    let f = p.packages[0].dir.join("lib.a.rn");
    let tamper = || {
        let mut perm = std::fs::metadata(&f).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(&f, perm).unwrap();
        std::fs::write(&f, "mod x\n# changed\n").unwrap();
    };
    tamper();
    let mut ctx = Ctx::new(w.ctx.cache.clone());
    ctx.git_config = w.ctx.git_config.clone();
    ctx.verify = true;
    // fetch notices, and puts the real files back.
    sync(&ctx, &w.project, true).unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "mod x\n# lib.a\n");
    // Removing the lock line doesn't make it trust a changed copy either.
    tamper();
    let lock = w.read(LOCK);
    std::fs::write(w.project.join(LOCK), lock.lines().filter(|l| !l.contains("lib.a")).map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    sync(&ctx, &w.project, false).unwrap();
    assert_eq!(w.read(LOCK), lock);
}

#[test]
fn manifest_details() {
    let dir = Path::new("/p");
    let m = parse_manifest("\u{feff}need a.b/c/d v1.0.0\tuses\tnet\nneed a.b/c/e v1.0.0  as  e2   uses  env(\"HOME\")\n", dir).unwrap();
    assert_eq!(caps_to_string(&m.needs[0].caps), "net");
    assert_eq!(caps_to_string(&m.needs[1].caps), "env(\"HOME\")");
    for bad in ["none", "true", "std"] {
        assert!(parse_manifest(&format!("need a.b/c/d v1.0.0 as {bad}"), dir).is_err(), "{bad}");
    }
    assert!(!kept("queue/tests/a.rn"));
    assert!(kept("queue/queue.rn"));
}
