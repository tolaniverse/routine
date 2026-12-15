//! Routine compiler: `.rn` source -> C -> native binary.
//!
//! Pipeline (to be built milestone by milestone):
//!   lex -> parse -> check (types, mut, unused, capabilities) -> emit C -> clang

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A compile error pointing at a source line (1-based).
#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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

/// Translate Routine source into C source.
pub fn compile_to_c(source: &str) -> Result<String, Vec<Diagnostic>> {
    let mut program = crate::parser::parse(source).map_err(|d| vec![d])?;
    let diags = crate::check::check(&mut program);
    if !diags.is_empty() {
        return Err(diags);
    }
    Ok(crate::emit::emit(&program))
}

/// Compile `file` into a native binary inside `out_dir`. Returns the binary path.
pub fn build(file: &Path, out_dir: &Path) -> Result<PathBuf, BuildFailure> {
    let source = std::fs::read_to_string(file)
        .map_err(|e| BuildFailure::Tool(format!("cannot read {}: {e}", file.display())))?;
    let c_code = compile_to_c(&source).map_err(BuildFailure::Compile)?;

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

    let runtime_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime");
    // `cc` is the system C compiler (Apple clang on macOS). Override with ROUTINE_CC.
    let mut cc = Command::new(std::env::var("ROUTINE_CC").unwrap_or_else(|_| "cc".into()));
    cc.arg("-O2").arg("-std=c11").arg("-pthread").arg("-w").arg("-I").arg(&runtime_dir);
    cc.arg(&c_path);
    if let Ok(entries) = std::fs::read_dir(&runtime_dir) {
        let mut runtime_sources: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|ext| ext == "c"))
            .collect();
        runtime_sources.sort();
        cc.args(runtime_sources);
    }
    // dlopen lives in libdl on older Linux systems (and is harmless elsewhere).
    if cfg!(target_os = "linux") {
        cc.arg("-ldl").arg("-lm");
    }
    cc.arg("-o").arg(&bin_path);

    let out = cc
        .output()
        .map_err(|e| BuildFailure::Tool(format!("cannot run C compiler: {e}")))?;
    if !out.status.success() {
        return Err(BuildFailure::Tool(format!(
            "C compiler failed (this is a bug in the Routine compiler):\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(bin_path)
}
