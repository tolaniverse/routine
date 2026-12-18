//! Routine compiler: `.rn` source -> C -> native binary.
//!
//! Pipeline: load every file (lex, parse) -> check (types, mut, unused,
//! capabilities) -> emit C -> clang

use crate::ast::Program;
use crate::load;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A compile error pointing at a source line (1-based).
#[derive(Debug, Clone)]
pub struct Diagnostic {
    /// `None` for the file the compiler was asked about.
    pub file: Option<PathBuf>,
    pub line: usize,
    pub message: String,
}

impl Diagnostic {
    pub fn new(line: usize, message: impl Into<String>) -> Diagnostic {
        Diagnostic { file: None, line, message: message.into() }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.file {
            if self.line == 0 {
                return write!(f, "{}: {}", file.display(), self.message);
            }
            write!(f, "{} ", file.display())?;
        }
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// Why a build failed.
#[derive(Debug)]
pub enum BuildFailure {
    /// The program is invalid Routine code.
    Compile(Vec<Diagnostic>),
    /// Reading files, writing C, or running clang failed.
    Tool(String),
}

impl fmt::Display for BuildFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildFailure::Compile(diags) => {
                for (i, d) in diags.iter().enumerate() {
                    if i > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "error: {d}")?;
                }
                Ok(())
            }
            BuildFailure::Tool(msg) => write!(f, "error: {msg}"),
        }
    }
}

/// Read, parse and check a program, or a module on its own.
pub fn check(file: &Path) -> Result<Program, BuildFailure> {
    let mut prog = load::load(file)
        .map_err(|e| BuildFailure::Tool(format!("cannot read {}: {e}", file.display())))?;
    let diags = crate::check::check(&mut prog);
    if diags.is_empty() { Ok(prog) } else { Err(BuildFailure::Compile(diags)) }
}

/// `cc` is the system C compiler (Apple clang on macOS). Override with ROUTINE_CC.
fn c_compiler(runtime_dir: &Path) -> Command {
    let mut cc = Command::new(std::env::var("ROUTINE_CC").unwrap_or_else(|_| "cc".into()));
    cc.arg("-O2").arg("-std=c11").arg("-pthread").arg("-w").arg("-I").arg(runtime_dir);
    cc
}

/// The runtime's C sources, part of this program so that it works wherever it
/// is installed.
const RUNTIME: &[(&str, &str)] = &[
    ("rt.h", include_str!("../runtime/rt.h")),
    ("rt.c", include_str!("../runtime/rt.c")),
    ("net.inc", include_str!("../runtime/net.inc")),
    ("icmp.inc", include_str!("../runtime/icmp.inc")),
    ("json.inc", include_str!("../runtime/json.inc")),
    ("float.inc", include_str!("../runtime/float.inc")),
    ("map.inc", include_str!("../runtime/map.inc")),
    ("sched.inc", include_str!("../runtime/sched.inc")),
];

fn no_compiler(e: std::io::Error) -> BuildFailure {
    let cc = std::env::var("ROUTINE_CC").unwrap_or_else(|_| "cc".into());
    let hint = if cfg!(target_os = "macos") {
        "install it with `xcode-select --install`"
    } else {
        "install it with your package manager, e.g. `apt install gcc libc6-dev`"
    };
    BuildFailure::Tool(format!("Routine needs a C compiler, but `{cc}` can't be run ({e}); {hint}, or set ROUTINE_CC"))
}

/// Where compiled runtimes are kept between builds.
fn cache_dir() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    set("XDG_CACHE_HOME").or_else(|| set("HOME").map(|h| h.join(".cache"))).map(|c| c.join("routine"))
}

/// The folder with the runtime's sources, and the runtime ready to link.
/// Compiled once per version and C compiler setting, then reused.
fn runtime(out_dir: &Path) -> Result<(PathBuf, PathBuf), BuildFailure> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::env::var("ROUTINE_CC").ok().hash(&mut h);
    RUNTIME.hash(&mut h);
    let name = format!("runtime-{:016x}", h.finish());
    // Build in a folder of our own, then move it into place: several builds
    // may run at once.
    let prepare = |base: &Path| -> std::io::Result<PathBuf> {
        let tmp = base.join(format!("{name}.{}", std::process::id()));
        std::fs::create_dir_all(&tmp)?;
        for (file, text) in RUNTIME {
            std::fs::write(tmp.join(file), text)?;
        }
        Ok(tmp)
    };
    let mut failure = None;
    for base in cache_dir().iter().map(PathBuf::as_path).chain([out_dir]) {
        let dir = base.join(&name);
        let object = dir.join("rt.o");
        if object.exists() {
            return Ok((dir, object));
        }
        let tmp = match prepare(base) {
            Ok(tmp) => tmp,
            Err(e) => {
                failure = Some(format!("cannot write to {}: {e}", base.display()));
                continue; // e.g. a read-only home folder
            }
        };
        let out = c_compiler(&tmp).arg("-c").arg(tmp.join("rt.c")).arg("-o").arg(tmp.join("rt.o")).output().map_err(no_compiler)?;
        if !out.status.success() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(BuildFailure::Tool(format!(
                "the C compiler can't build Routine's runtime:\n{}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        if std::fs::rename(&tmp, &dir).is_err() {
            let _ = std::fs::remove_dir_all(&tmp); // another build was first
        }
        // A ROUTINE_CC that only checks syntax makes no object file.
        let ready = if object.exists() { object } else { dir.join("rt.c") };
        return Ok((dir, ready));
    }
    Err(BuildFailure::Tool(failure.unwrap_or_default()))
}

/// Compile `file` into a native binary inside `out_dir`. Returns the binary path.
pub fn build(file: &Path, out_dir: &Path) -> Result<PathBuf, BuildFailure> {
    let prog = check(file)?;
    if prog.library {
        let what = format!("no `rn main` found; this file is module `{}`, so run the program that imports it", prog.files[0].module);
        return Err(BuildFailure::Compile(vec![Diagnostic::new(1, what)]));
    }
    let prog = crate::generic::expand(&prog).map_err(|d| BuildFailure::Compile(vec![d]))?;
    let c_code = crate::emit::emit(&prog);

    let stem = file
        .with_extension("")
        .to_string_lossy()
        .replace(['/', '\\'], "_");
    std::fs::create_dir_all(out_dir)
        .map_err(|e| BuildFailure::Tool(format!("cannot create {}: {e}", out_dir.display())))?;
    let c_path = out_dir.join(format!("{stem}.c"));
    let bin_path = out_dir.join(&stem);
    std::fs::write(&c_path, c_code)
        .map_err(|e| BuildFailure::Tool(format!("cannot write {}: {e}", c_path.display())))?;

    let (runtime_dir, runtime) = runtime(out_dir)?;
    let mut cc = c_compiler(&runtime_dir);
    cc.arg(&c_path).arg(runtime);
    // dlopen lives in libdl on older Linux systems (and is harmless elsewhere).
    if cfg!(target_os = "linux") {
        cc.arg("-ldl").arg("-lm");
    }
    cc.arg("-o").arg(&bin_path);

    let out = cc
        .output()
        .map_err(no_compiler)?;
    if !out.status.success() {
        return Err(BuildFailure::Tool(format!(
            "C compiler failed (this is a bug in the Routine compiler):\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(bin_path)
}
