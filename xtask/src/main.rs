//! Developer commands. Run with `cargo xtask <command>`.
use std::{env, fs, path::{Path, PathBuf}, process::{Command, ExitCode}};

const RUST_VERSION: &str = "1.100.1";
type Res = Result<(), String>;

fn main() -> ExitCode {
    let r = match env::args().nth(1).as_deref() {
        Some("setup") => setup(),
        Some("check") => check(),
        _ => Err("usage: cargo xtask <setup|check>".into()),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => { eprintln!("xtask: {e}"); ExitCode::FAILURE }
    }
}

fn root() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf() }

fn run(program: &str, args: &[&str]) -> Res {
    println!("> {program} {}", args.join(" "));
    let s = Command::new(program).args(args).current_dir(root()).status().map_err(|e| format!("{program}: {e}"))?;
    if s.success() { Ok(()) } else { Err(format!("{program} failed with {s}")) }
}

/// Checks the compiler version and builds the shader compiler stand-in.
fn setup() -> Res {
    let out = Command::new("rustc").arg("-V").current_dir(root()).output().map_err(|e| e.to_string())?;
    let v = String::from_utf8_lossy(&out.stdout);
    if !v.contains(RUST_VERSION) { return Err(format!("expected Rust {RUST_VERSION}, found {}", v.trim())); }
    run("cargo", &["build", "-q", "--release", "--manifest-path", "tools/fxc-shim/Cargo.toml", "--target-dir", "target/tools"])?;
    let bin = root().join("tools/bin");
    fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    fs::copy(root().join("target/tools/release/fxc.exe"), bin.join("fxc.exe")).map_err(|e| e.to_string())?;
    println!("ready");
    Ok(())
}

/// Everything that must pass before work is called done.
fn check() -> Res {
    run("cargo", &["fmt", "--all", "--check"])?;
    run("cargo", &["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])?;
    run("cargo", &["test", "--workspace"])
}
