//! Developer commands. Run with `cargo xtask <command>`.
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

const RUST_VERSION: &str = "1.100.1";
type Res = Result<(), String>;

fn main() -> ExitCode {
    let r = match env::args().nth(1).as_deref() {
        Some("setup") => setup(),
        Some("check") => check(),
        Some("bench") => bench(),
        Some("layers") => layers(),
        _ => Err("usage: cargo xtask <setup|check|bench|layers>".into()),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn run(program: &str, args: &[&str]) -> Res {
    println!("> {program} {}", args.join(" "));
    let s = Command::new(program).args(args).current_dir(root()).status().map_err(|e| format!("{program}: {e}"))?;
    if s.success() { Ok(()) } else { Err(format!("{program} failed with {s}")) }
}

/// Checks the compiler version and builds the shader compiler stand-in.
fn setup() -> Res {
    let out = Command::new("rustc").arg("-V").current_dir(root()).output().map_err(|e| e.to_string())?;
    let v = String::from_utf8_lossy(&out.stdout);
    if !v.contains(RUST_VERSION) {
        return Err(format!("expected Rust {RUST_VERSION}, found {}", v.trim()));
    }
    run("cargo", &["build", "-q", "--release", "--manifest-path", "tools/fxc-shim/Cargo.toml", "--target-dir", "target/tools"])?;
    let bin = root().join("tools/bin");
    fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    fs::copy(root().join("target/tools/release/fxc.exe"), bin.join("fxc.exe")).map_err(|e| e.to_string())?;
    println!("ready");
    Ok(())
}

/// Everything that must pass before work is called done.
fn check() -> Res {
    layers()?;
    run("cargo", &["fmt", "--all", "--check"])?;
    run("cargo", &["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])?;
    run("cargo", &["test", "--workspace"])
}

/// Launches the release build and records the result in docs/bench.csv.
fn bench() -> Res {
    const RUNS: usize = 12;
    run("cargo", &["build", "--release", "-p", "app"])?;
    let exe = root().join("target/release/app.exe");
    let size = fs::metadata(&exe).map_err(|e| e.to_string())?.len();
    let out = env::temp_dir().join(format!("app-bench-{}.txt", std::process::id()));
    let (mut ms, mut mb) = (vec![], vec![]);
    let load = cpu_load();
    for i in 0..RUNS {
        let _ = fs::remove_file(&out);
        let s = Command::new(&exe).arg("-bench").arg(&out).status().map_err(|e| e.to_string())?;
        let text = fs::read_to_string(&out).map_err(|e| format!("no result from the app ({s}): {e}"))?;
        let (a, b) = text.split_once(',').ok_or("unexpected result")?;
        // The first launch warms the file cache.
        if i > 0 {
            ms.push(a.parse::<u64>().map_err(|e| e.to_string())?);
            mb.push(b.parse::<u64>().map_err(|e| e.to_string())?);
        }
    }
    let _ = fs::remove_file(&out);
    ms.sort_unstable();
    mb.sort_unstable();
    let (n, commit) =
        (ms.len(), Command::new("git").args(["describe", "--always", "--dirty"]).current_dir(root()).output().map_err(|e| e.to_string())?);
    let line = format!(
        "{},{},{},{},{},{:.1},{load}",
        String::from_utf8_lossy(&commit.stdout).trim(),
        ms[n / 2],
        ms[0],
        ms[n - 1],
        mb[n / 2],
        size as f64 / 1_048_576.0
    );
    let csv = root().join("docs/bench.csv");
    let old = fs::read_to_string(&csv)
        .unwrap_or_else(|_| "commit,launch_ms_median,launch_ms_min,launch_ms_max,private_mb,exe_mb,other_cpu_percent\n".into());
    fs::write(&csv, format!("{old}{line}\n")).map_err(|e| e.to_string())?;
    println!("launch {} ms median ({}-{}), {} MB private, exe {:.1} MB", ms[n / 2], ms[0], ms[n - 1], mb[n / 2], size as f64 / 1_048_576.0);
    if load > 15 {
        println!("NOT RELIABLE: other programs were using {load}% of the CPU");
    } else if ms[n / 2] > 250 {
        println!("OVER BUDGET: launch should be 250 ms or less");
    }
    Ok(())
}

/// How busy the computer is before we start, in percent.
fn cpu_load() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemTimes(idle: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    }
    let read = || {
        let (mut idle, mut kernel, mut user) = (0u64, 0u64, 0u64);
        // SAFETY: three pointers to local values. Kernel time includes idle time.
        unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        (idle, kernel + user)
    };
    let a = read();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let b = read();
    100 - 100 * (b.0 - a.0) / (b.1 - a.1).max(1)
}

/// Keeps the layers in docs/IMPLEMENTATION_PLAN.md apart: only `app` may use
/// GPUI, only `tds` may name the driver, and `tsql` depends on nothing.
fn layers() -> Res {
    let dir = root().join("crates");
    let mut broken = vec![];
    for e in fs::read_dir(&dir).map_err(|e| e.to_string())? {
        let name = e.map_err(|e| e.to_string())?.file_name().to_string_lossy().into_owned();
        let manifest = fs::read_to_string(dir.join(&name).join("Cargo.toml")).map_err(|e| format!("{name}: {e}"))?;
        for dependency in dependencies(&manifest) {
            let allowed = match dependency {
                d if d.starts_with("gpui") => name == "app",
                "mssql-tds" => name == "tds",
                _ => name != "tsql",
            };
            if !allowed {
                broken.push(format!("{name} must not depend on {dependency}"));
            }
        }
    }
    if broken.is_empty() { Ok(()) } else { Err(broken.join("\n")) }
}

/// Names under `[dependencies]`. Development dependencies are free.
fn dependencies(manifest: &str) -> impl Iterator<Item = &str> {
    let from = manifest.find("[dependencies]").map_or(manifest.len(), |i| i + "[dependencies]".len());
    manifest[from..]
        .lines()
        .take_while(|l| !l.starts_with('['))
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(n, _)| n.trim())
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_only_real_dependencies() {
        let m = "[package]\nname = \"x\"\n\n[dependencies]\n# gpui = no\ngpui-kit = \"1\"\ntds = { path = \"../tds\" }\n\n[dev-dependencies]\nmssql-tds = \"1\"\n";
        assert_eq!(super::dependencies(m).collect::<Vec<_>>(), ["gpui-kit", "tds"]);
    }
}
