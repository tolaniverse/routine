//! `routine test`: runs every `.rn` file under a folder and checks it against
//! the expectations written in its comments. See tests/README.md for the format.

use crate::compiler::{self, BuildFailure};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

/// How long one test may run: 10 s, or ROUTINE_TEST_timeout() seconds (for slow
/// builds, such as with sanitizers).
fn timeout() -> Duration {
    let secs = std::env::var("ROUTINE_TEST_timeout()").ok().and_then(|s| s.parse().ok()).unwrap_or(10);
    Duration::from_secs(secs)
}

/// What a test file says should happen.
#[derive(Debug, Default, PartialEq)]
struct Expect {
    /// `# expect-output:` block: exact stdout.
    output: Option<String>,
    /// `# expect-crash: kind`: the program must crash with this kind.
    crash: Option<String>,
    /// Trailing `# error: message` comments: (line, message) compile errors.
    errors: Vec<(usize, String)>,
    /// `# expect-exit: N`: the exit code (default 0).
    exit: Option<i32>,
    /// `# expect-stderr: text`: stderr must contain this.
    stderr: Option<String>,
    /// `# stdin:` block: what the program can read. Nothing by default.
    stdin: String,
    /// `# expect-error: text`: it must not compile, and an error anywhere
    /// (another file, routine.mod) must contain this.
    error: Option<String>,
}

fn parse_expect(source: &str) -> Expect {
    let mut expect = Expect::default();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;

    // Header: the run of comment lines at the top of the file.
    while i < lines.len() && lines[i].trim_start().starts_with('#') {
        let line = lines[i].trim();
        if line == "# expect-output:" || line == "# stdin:" {
            let mut out = Vec::new();
            i += 1;
            while i < lines.len() {
                let l = lines[i].trim();
                if !l.starts_with('#') || l.starts_with("# expect-") || l == "# stdin:" {
                    break;
                }
                out.push(l.strip_prefix("# ").or(l.strip_prefix('#')).unwrap_or(""));
                i += 1;
            }
            let text = out.join("\n");
            if line == "# stdin:" {
                expect.stdin = text + "\n";
            } else {
                expect.output = Some(text);
            }
            continue;
        }
        if let Some(kind) = line.strip_prefix("# expect-crash:") {
            expect.crash = Some(kind.trim().to_string());
        }
        if let Some(text) = line.strip_prefix("# expect-error:") {
            expect.error = Some(text.trim().to_string());
        }
        if let Some(code) = line.strip_prefix("# expect-exit:") {
            expect.exit = code.trim().parse().ok();
        }
        if let Some(text) = line.strip_prefix("# expect-stderr:") {
            expect.stderr = Some(text.trim().to_string());
        }
        i += 1;
    }

    // Body: trailing `# error:` markers on the offending lines.
    for (n, line) in lines.iter().enumerate().skip(i) {
        if let Some(pos) = line.find("# error:") {
            let msg = line[pos + "# error:".len()..].trim().to_string();
            expect.errors.push((n + 1, msg));
        }
    }
    expect
}

enum Outcome {
    Pass,
    Fail(String),
}

fn run_one(file: &Path, out_dir: &Path) -> Outcome {
    let source = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) => return Outcome::Fail(format!("cannot read file: {e}")),
    };
    let expect = parse_expect(&source);
    if expect.output.is_none()
        && expect.crash.is_none()
        && expect.errors.is_empty()
        && expect.exit.is_none()
        && expect.stderr.is_none()
        && expect.error.is_none()
    {
        return Outcome::Fail(
            "test has no expectations (expect-output, expect-crash, or # error:)".into(),
        );
    }

    if let Some(text) = &expect.error {
        return match compiler::check(file) {
            Ok(_) => Outcome::Fail("expected a compile error, but it compiled".into()),
            Err(BuildFailure::Tool(msg)) => Outcome::Fail(msg),
            Err(BuildFailure::Compile(diags)) if diags.iter().any(|d| d.to_string().contains(text.as_str())) => Outcome::Pass,
            Err(BuildFailure::Compile(diags)) => {
                let got: Vec<String> = diags.iter().map(|d| format!("got: {d}")).collect();
                Outcome::Fail(format!("expected an error with: {text}\n{}", got.join("\n")))
            }
        };
    }

    if !expect.errors.is_empty() {
        let diags = match compiler::check(file) {
            Ok(_) => return Outcome::Fail("expected a compile error, but it compiled".into()),
            Err(BuildFailure::Tool(msg)) => return Outcome::Fail(msg),
            Err(BuildFailure::Compile(diags)) => diags,
        };
        let mut problems = Vec::new();
        for (line, msg) in &expect.errors {
            let found = diags
                .iter()
                .any(|d| d.file.is_none() && d.line == *line && d.message.contains(msg.as_str()));
            if !found {
                problems.push(format!("expected on line {line}: {msg}"));
            }
        }
        if problems.is_empty() {
            return Outcome::Pass;
        }
        let got: Vec<String> = diags.iter().map(|d| format!("got: {d}")).collect();
        return Outcome::Fail(format!("{}\n{}", problems.join("\n"), got.join("\n")));
    }

    let binary = match compiler::build(file, out_dir) {
        Ok(b) => b,
        Err(failure) => return Outcome::Fail(format!("expected to compile, but:\n{failure}")),
    };
    let (code, stdout, stderr) = match run_with_timeout(&binary, &expect.stdin) {
        Ok(r) => r,
        Err(e) => return Outcome::Fail(e),
    };

    if let Some(kind) = &expect.crash {
        let marker = format!("crash: {kind}");
        if code == Some(0) || !stderr.contains(&marker) {
            return Outcome::Fail(format!(
                "expected crash: {kind}\ngot exit code {code:?}, stderr: {}",
                stderr.trim()
            ));
        }
    } else if code != Some(expect.exit.unwrap_or(0)) {
        return Outcome::Fail(format!(
            "expected exit code {}, got {code:?}\nstderr: {}",
            expect.exit.unwrap_or(0),
            stderr.trim()
        ));
    }

    if let Some(want) = &expect.stderr {
        if !stderr.contains(want.as_str()) {
            return Outcome::Fail(format!("expected stderr to contain: {want}\ngot: {}", stderr.trim()));
        }
    }

    if let Some(want) = &expect.output {
        let got = stdout.trim_end_matches('\n');
        if got != want {
            return Outcome::Fail(format!(
                "expected output:\n{}\ngot:\n{}",
                indent(want),
                indent(got)
            ));
        }
    }
    Outcome::Pass
}

fn run_with_timeout(binary: &Path, input: &str) -> Result<(Option<i32>, String, String), String> {
    let mut child = Command::new(binary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run binary: {e}"))?;
    if let Some(mut to) = child.stdin.take() {
        let input = input.to_string();
        // The program may not read it all.
        std::thread::spawn(move || std::io::Write::write_all(&mut to, input.as_bytes()));
    }
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > timeout() => {
                let _ = child.kill();
                return Err(format!("timed out after {}s", timeout().as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(format!("waiting for binary failed: {e}")),
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("reading output failed: {e}"))?;
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

fn indent(s: &str) -> String {
    s.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            // tests/net needs a server; it has its own runner (run.sh).
            if path.ends_with("tests/net") {
                continue;
            }
            collect(&path, files);
        } else if path.extension().is_some_and(|e| e == "rn") {
            // Parts of other tests: no `rn main`, and nothing to expect.
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if !crate::load::header(&text).1 && !text.contains("# expect-") && !text.contains("# error:") {
                continue;
            }
            files.push(path);
        }
    }
}

pub fn run_all(target: &Path) -> ExitCode {
    let mut files = Vec::new();
    if target.is_file() {
        files.push(target.to_path_buf());
    } else {
        collect(target, &mut files);
    }
    files.sort();
    if files.is_empty() {
        eprintln!("no .rn tests found under {}", target.display());
        return ExitCode::from(2);
    }

    let out_dir = Path::new("build/tests");
    let (mut passed, mut failed) = (0, 0);
    for file in &files {
        let name = file
            .strip_prefix(target)
            .unwrap_or(file)
            .with_extension("")
            .display()
            .to_string();
        let name = if name.is_empty() { file.display().to_string() } else { name };
        let dots = ".".repeat(40usize.saturating_sub(name.len()).max(3));
        match run_one(file, out_dir) {
            Outcome::Pass => {
                passed += 1;
                println!("  {name} {dots} ok");
            }
            Outcome::Fail(why) => {
                failed += 1;
                println!("  {name} {dots} FAIL");
                println!("{}", indent(&indent(&why)));
            }
        }
    }
    println!("  {passed} passed, {failed} failed");
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_output_block() {
        let e = parse_expect("# expect-output:\n# a\n#\n# b\nrn main {}\n");
        assert_eq!(e.output.as_deref(), Some("a\n\nb"));
    }

    #[test]
    fn parses_crash_and_errors() {
        let e = parse_expect("# expect-crash: overflow\nrn main {\n  x = 1 # error: boom\n}\n");
        assert_eq!(e.crash.as_deref(), Some("overflow"));
        assert_eq!(e.errors, vec![(3, "boom".to_string())]);
    }

    #[test]
    fn parses_stdin() {
        let e = parse_expect("# stdin:\n# a\n#\n# expect-output:\n# b\nrn main {}\n");
        assert_eq!((e.stdin.as_str(), e.output.as_deref()), ("a\n\n", Some("b")));
    }

    #[test]
    fn header_markers_are_not_body_errors() {
        let e = parse_expect("# expect-output:\n# # error: not a marker\nrn main {}\n");
        assert!(e.errors.is_empty());
    }
}
