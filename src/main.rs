mod ast;
mod check;
mod compiler;
mod doc;
mod emit;
mod fmt;
mod generic;
mod lexer;
mod load;
mod lsp;
mod netlib;
mod pkg;
mod sha256;
mod parser;
mod testrun;

use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "\
Routine: a small language for background work

usage:
  routine run <file> [args]    compile and run a .rn file
  routine build <file>         compile to a binary in ./build
  routine check <file>         report errors without building
  routine fmt [--check] [path] tidy .rn files (default: this folder)
  routine doc <file> [--run]   print documentation (--run measures it too)
  routine test [path]          run .rn tests (default: tests)
  routine lsp                  language server, for editors
  routine init [folder]        start a project with a routine.mod
  routine add <path>[@version] add a package, like github.com/acme/shared
  routine remove <name>        remove a package
  routine update [name]        newest versions with the same MAJOR
  routine fetch [--locked]     update routine.lock and download packages
  routine --version";

/// Code is a tree, and walking it needs stack for every level. The parser limits
/// the levels; this much stack is enough for all of them.
const STACK: usize = 512 << 20;

fn main() -> ExitCode {
    let work = std::thread::Builder::new().stack_size(STACK).spawn(start).expect("a thread for the compiler");
    work.join().unwrap_or(ExitCode::from(101))
}

fn start() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("test") => {
            let dir = args.get(1).map(String::as_str).unwrap_or("tests");
            testrun::run_all(Path::new(dir))
        }
        Some("lsp") => lsp::run(),
        Some("--version" | "-V" | "version") => {
            println!("routine {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help" | "-h" | "help") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some("fmt") => {
            if fmt::run(&args[1..]) { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Some("doc") => {
            let run = args.iter().any(|a| a == "--run");
            match args.iter().skip(1).find(|a| !a.starts_with("--")) {
                Some(file) => match doc::doc(Path::new(file), run) {
                    Ok(text) => {
                        print!("{text}");
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        ExitCode::FAILURE
                    }
                },
                None => usage(),
            }
        }
        Some("init") => packages(pkg::init(Path::new(args.get(1).map_or(".", String::as_str))).map(|made| {
            made.iter().map(|m| format!("created {m}")).collect()
        })),
        Some("add") if args.len() > 1 => packages(pkg::here().and_then(|d| pkg::add(&ctx(), &d, &args[1..]))),
        Some("remove") if args.len() == 2 => packages(pkg::here().and_then(|d| pkg::remove(&ctx(), &d, &args[1]))),
        Some("update") if args.len() <= 2 => packages(pkg::here().and_then(|d| pkg::update(&ctx(), &d, args.get(1).map(String::as_str)))),
        Some("fetch") if args.len() <= 2 => {
            let locked = args.get(1).map(String::as_str) == Some("--locked");
            if args.len() == 2 && !locked {
                return usage();
            }
            packages(pkg::here().and_then(|d| pkg::sync(&ctx(), &d, locked)))
        }
        Some("check") => match args.get(1) {
            Some(file) => check(Path::new(file)),
            None => usage(),
        },
        Some("build") | Some("run") => match args.get(1) {
            Some(file) => build_or_run(&args[0], Path::new(file), &args[2..]),
            None => usage(),
        },
        _ => usage(),
    }
}

fn ctx() -> pkg::Ctx {
    let mut c = pkg::Ctx::from_env();
    c.say = true;
    c
}

/// Print what a package command did.
fn packages(r: Result<Vec<String>, String>) -> ExitCode {
    match r {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn check(file: &Path) -> ExitCode {
    match compiler::check(file) {
        Ok(_) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("{failure}");
            ExitCode::FAILURE
        }
    }
}

fn build_or_run(cmd: &str, file: &Path, args: &[String]) -> ExitCode {
    let out_dir = Path::new("build");
    let binary = match compiler::build(file, out_dir) {
        Ok(binary) => binary,
        Err(failure) => {
            eprintln!("{failure}");
            return ExitCode::FAILURE;
        }
    };
    if cmd == "build" {
        println!("{}", binary.display());
        return ExitCode::SUCCESS;
    }
    match std::process::Command::new(&binary).args(args).status() {
        Ok(status) => match status.code() {
            Some(code) => ExitCode::from(code.clamp(0, 255) as u8),
            None => ExitCode::FAILURE, // killed by a signal
        },
        Err(e) => {
            eprintln!("could not run {}: {e}", binary.display());
            ExitCode::FAILURE
        }
    }
}
