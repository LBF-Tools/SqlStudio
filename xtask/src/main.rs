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
        Some("deny") => deny(),
        Some("seed") => seed(env::args().nth(2).as_deref() == Some("again")),
        Some("bench") => bench(),
        Some("measure") => measure(),
        Some("layers") => layers(),
        Some("licenses") => licenses(&root().join("target/LICENSES.txt")),
        Some("package") => package(),
        Some("where") => address(&env::args().skip(2).collect::<Vec<_>>()),
        _ => Err("usage: cargo xtask <setup|check|deny|seed [again]|bench|measure|layers|licenses|package|where ADDRESS...>".into()),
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

/// Everything that must pass before work is called done. What does not wait for
/// the compiler runs beside it, and the tests of all crates at the same time.
fn check() -> Res {
    layers()?;
    let deny = deny_exe()?;
    together(&[
        ("format", "cargo", &["fmt", "--all", "--check"]),
        ("known holes", &deny, HOLES),
        ("libraries", &deny, LIBRARIES),
        ("clippy", "cargo", &["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"]),
    ])?;
    tests()
}

const HOLES: &[&str] = &["check", "--hide-inclusion-graph", "advisories"];
const LIBRARIES: &[&str] = &["check", "--hide-inclusion-graph", "bans", "licenses", "sources"];

/// Known holes, licenses and origins of all libraries, as `deny.toml` says.
fn deny() -> Res {
    let deny = deny_exe()?;
    together(&[("known holes", &deny, HOLES), ("libraries", &deny, LIBRARIES)])
}

/// Builds the tests of all crates and runs them at the same time. Those of the
/// window measure times, so they come when the others are done.
fn tests() -> Res {
    println!("> cargo test --workspace --no-run");
    let out = Command::new("cargo")
        .args(["test", "--workspace", "--no-run", "--color", "never"])
        .current_dir(root())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(format!("{text}\nthe tests cannot be built"));
    }
    let all: Vec<PathBuf> = test_programs(&text).map(|p| root().join(p)).collect();
    if all.is_empty() {
        return Err(format!("{text}\nno tests were found"));
    }
    let of_window = |p: &&PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("app-"));
    let (window, others): (Vec<_>, Vec<_>) = all.iter().partition(of_window);
    if window.is_empty() {
        return Err("the tests of the window were not found".into());
    }
    // They share one small server, which makes and drops databases one by one. With
    // more tests at a time they only wait for each other, and some give up.
    at_once(&others, Some("6"))?;
    at_once(&window, None)?;
    run("cargo", &["test", "--workspace", "--doc", "-q"])
}

/// The programs in `Executable unittests src\lib.rs (target\debug\deps\x-1.exe)`.
fn test_programs(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|l| l.trim_start().starts_with("Executable ")).filter_map(|l| l.rsplit_once('(')?.1.strip_suffix(')'))
}

/// Runs test programs beside each other and shows what each said, one by one.
fn at_once(programs: &[&PathBuf], tests: Option<&str>) -> Res {
    let mut running = vec![];
    for p in programs {
        let name = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
        // `cargo test` starts each in the folder of its crate. Ours find their
        // files without that, but a test should not be able to tell.
        let krate = name.rsplit_once('-').map_or("", |n| n.0).to_string();
        let folder = Some(root().join("crates").join(&krate)).filter(|d| d.is_dir()).unwrap_or_else(root);
        let p = p.to_path_buf();
        let mut c = Command::new(p);
        c.current_dir(folder);
        if let Some(n) = tests.filter(|_| env::var_os("RUST_TEST_THREADS").is_none()) {
            c.env("RUST_TEST_THREADS", n);
        }
        running.push((name, std::thread::spawn(move || c.output())));
    }
    let mut failed = vec![];
    for (name, r) in running {
        let out = r.join().map_err(|_| format!("{name}: could not be waited for"))?.map_err(|e| format!("{name}: {e}"))?;
        println!("== {name}\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        if !out.status.success() {
            failed.push(name);
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(format!("tests failed in {}", failed.join(", "))) }
}

/// Built into `target/tools` the first time, not installed for everybody.
fn deny_exe() -> Result<String, String> {
    const VERSION: &str = "0.22.3";
    let dir = root().join("target/tools/deny");
    let exe = dir.join("bin/cargo-deny.exe");
    if !exe.is_file() {
        run("cargo", &["install", "cargo-deny", "--version", VERSION, "--locked", "--root", &dir.to_string_lossy()])?;
    }
    Ok(exe.to_string_lossy().into())
}

/// Makes the databases that `measure` and tools/compare need, on LocalDB or
/// `TEST_SQL_SERVER`. One that exists is left alone, unless `again` is said.
fn seed(again: bool) -> Res {
    let server = server();
    run("cargo", &["build", "--release", "-p", "meta", "--example", "seed", "--example", "seed_rows"])?;
    let exe = |name: &str| root().join(format!("target/release/examples/{name}.exe")).to_string_lossy().to_string();
    let (objects, rows) = (exe("seed"), exe("seed_rows"));
    let args = |database: &'static str| -> Vec<&str> { [server.as_str(), database].into_iter().chain(again.then_some("again")).collect() };
    let (a, b) = (args("SqlStudioMany"), args("SqlStudioBench"));
    together(&[("objects", &objects, &a), ("rows", &rows, &b)])
}

fn server() -> String {
    env::var("TEST_SQL_SERVER").unwrap_or(r"(localdb)\SqlStudioDev".into())
}

/// Runs things that do not need each other at the same time, waits for all of
/// them, and says which failed.
fn together(all: &[(&str, &str, &[&str])]) -> Res {
    let mut running = vec![];
    for (name, program, args) in all {
        println!("> {program} {}", args.join(" "));
        running.push((name, Command::new(program).args(*args).current_dir(root()).spawn().map_err(|e| format!("{program}: {e}"))));
    }
    let mut failed = vec![];
    for (name, child) in running {
        match child.and_then(|mut c| c.wait().map_err(|e| e.to_string())) {
            Ok(s) if s.success() => {}
            Ok(s) => failed.push(format!("{name} failed with {s}")),
            Err(e) => failed.push(format!("{name}: {e}")),
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(failed.join("\n")) }
}

/// Launches the release build and records the result in docs/bench.csv.
fn bench() -> Res {
    const RUNS: usize = 12;
    let exe = build()?;
    let size = fs::metadata(&exe).map_err(|e| e.to_string())?.len();
    let out = env::temp_dir().join(format!("app-bench-{}.txt", std::process::id()));
    // Not the data of whoever works here. The first launch fills it for the others.
    let data = env::temp_dir().join(format!("app-bench-{}", std::process::id()));
    fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    let (mut ms, mut mb) = (vec![], vec![]);
    let load = cpu_load();
    for i in 0..RUNS {
        let _ = fs::remove_file(&out);
        let s = Command::new(&exe).arg("-bench").arg(&out).env("LOCALAPPDATA", &data).status().map_err(|e| e.to_string())?;
        let text = fs::read_to_string(&out).map_err(|e| format!("no result from the app ({s}): {e}"))?;
        let (a, b) = text.split_once(',').ok_or("unexpected result")?;
        // The first launch warms the file cache.
        if i > 0 {
            ms.push(a.parse::<u64>().map_err(|e| e.to_string())?);
            mb.push(b.parse::<u64>().map_err(|e| e.to_string())?);
        }
    }
    let _ = (fs::remove_file(&out), fs::remove_dir_all(&data));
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
                _ => !["tsql", "markup", "flat"].contains(&name.as_str()),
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
    fn finds_the_programs_with_tests() {
        let said = "   Compiling a v0.1.0 (C:\\a)\n    Finished `test` profile in 1s\n  Executable unittests src\\lib.rs (target\\debug\\deps\\a-1.exe)\n  Executable tests\\server.rs (target\\debug\\deps\\server-2.exe)\n";
        assert_eq!(super::test_programs(said).collect::<Vec<_>>(), [r"target\debug\deps\a-1.exe", r"target\debug\deps\server-2.exe"]);
    }

    #[test]
    fn finds_only_real_dependencies() {
        let m = "[package]\nname = \"x\"\n\n[dependencies]\n# gpui = no\ngpui-kit = \"1\"\ntds = { path = \"../tds\" }\n\n[dev-dependencies]\nmssql-tds = \"1\"\n";
        assert_eq!(super::dependencies(m).collect::<Vec<_>>(), ["gpui-kit", "tds"]);
    }
}

/// The texts of the licenses of everything that ends up in the program.
fn licenses(to: &Path) -> Res {
    let out = Command::new("cargo")
        .args(["tree", "-p", "app", "-e", "normal", "--prefix", "none", "--no-dedupe", "-f", "{p}|{l}|{r}"])
        .current_dir(root())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    let cargo = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(env::var_os("USERPROFILE")?).join(".cargo")))
        .ok_or("no cargo folder")?;
    let registries: Vec<PathBuf> =
        fs::read_dir(cargo.join("registry/src")).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).collect();
    let mut lines: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.is_empty()).map(Into::into).collect();
    lines.sort_unstable();
    lines.dedup();
    let (mut list, mut without) = (String::new(), vec![]);
    // Text of a license, and who uses it. Many have the same.
    let mut texts: Vec<(String, String, Vec<String>)> = vec![];
    let sysroot = Command::new("rustc").args(["--print", "sysroot"]).current_dir(root()).output().map_err(|e| e.to_string())?;
    let library = Path::new(String::from_utf8_lossy(&sysroot.stdout).trim()).join("share/doc/rust/licenses");
    let mut add = |name: &str, dir: &Path| {
        let mut any = false;
        for f in fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()).filter(|f| f.is_file()) {
            let file = f.file_name().unwrap_or_default().to_string_lossy().to_uppercase();
            if !["LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "COPYRIGHT"].iter().any(|k| file.contains(k))
                || file.ends_with(".HTML")
            {
                continue;
            }
            let Ok(text) = fs::read_to_string(&f) else { continue };
            any = true;
            let same: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            match texts.iter_mut().find(|t| t.0 == same) {
                Some(t) => t.2.push(name.into()),
                None => texts.push((same, text, vec![name.into()])),
            }
        }
        any
    };
    for l in &lines {
        let mut parts = l.split('|');
        let (what, license, link) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let mut words = what.split(' ');
        let (name, version) = (words.next().unwrap_or(""), words.next().unwrap_or("").trim_start_matches('v'));
        let here = what.rsplit_once('(').map(|x| PathBuf::from(x.1.trim_end_matches(')'))).filter(|p| p.is_absolute());
        // Our own crates.
        if here.as_ref().is_some_and(|p| p.starts_with(root().join("crates"))) {
            continue;
        }
        let dirs = here.map_or_else(|| registries.iter().map(|r| r.join(format!("{name}-{version}"))).collect(), |p| vec![p]);
        let name = format!("{name} {version}");
        list += &format!("{name}: {license} {link}\n");
        if !dirs.iter().any(|d| add(&name, d)) {
            without.push(format!("{name} ({license})"));
        }
    }
    add("Rust standard library", &library);
    let own = fs::read_to_string(root().join("THIRD_PARTY_NOTICES.md")).map_err(|e| e.to_string())?;
    let mut text = format!("{own}\n\nLibraries\n=========\n\n{list}\n");
    if !without.is_empty() {
        text += &format!("These name their license but come without its text. The texts below apply: {}.\n", without.join(", "));
    }
    for (_, license, users) in &texts {
        text += &format!("\n{}\n{}\n\n{}\n", "-".repeat(80), users.join(", "), license.trim());
    }
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    fs::write(to, &text).map_err(|e| e.to_string())?;
    println!("{}: {} libraries, {} different texts, {} without a text", to.display(), list.lines().count(), texts.len(), without.len());
    Ok(())
}

/// The part of a source file between two marks, such as the product name, so
/// that there is only one place for it.
fn read_const(file: &str, before: &str) -> Result<String, String> {
    let text = fs::read_to_string(root().join(file)).map_err(|e| format!("{file}: {e}"))?;
    let at = text.find(before).ok_or(format!("{file} has no {before}"))? + before.len();
    text[at..].split('"').next().map(Into::into).ok_or(format!("{file} is not as expected"))
}

/// Builds the program as people get it. What is needed to read its crash reports
/// with `cargo xtask where` goes to `target/symbols`.
fn build() -> Result<PathBuf, String> {
    run("cargo", &["build", "--profile", "ship", "-p", "app"])?;
    let version = read_const("Cargo.toml", "version = \"")?;
    let (built, symbols, exe) =
        (root().join("target/ship/app.exe"), root().join("target/symbols"), root().join("target/ship/small/app.exe"));
    fs::create_dir_all(&symbols).map_err(|e| e.to_string())?;
    fs::create_dir_all(root().join("target/ship/small")).map_err(|e| e.to_string())?;
    fs::copy(&built, symbols.join(format!("{version}.exe"))).map_err(|e| e.to_string())?;
    run("objcopy", &["--strip-all", &built.to_string_lossy(), &exe.to_string_lossy()])?;
    Ok(exe)
}

/// Builds the installer into `target/installer`. Nothing is installed or sent.
///
/// `APP_UPDATES` is the address where new versions are published, and
/// `APP_SIGN` what signtool.exe needs to sign with a certificate.
fn package() -> Res {
    const PACKER: &str = "1.2.161";
    let name = read_const("crates/app/src/main.rs", "APP_NAME: &str = \"")?;
    // The program goes into a folder with this name in `%LocalAppData%`. Installing
    // empties that folder and uninstalling removes it, so it must never be the one
    // with the connections and the history, which is called `APP_ID` alone.
    let id = format!("{}App", read_const("crates/profiles/src/lib.rs", "APP_ID: &str = \"")?);
    let version = read_const("Cargo.toml", "version = \"")?;
    let vpk = root().join("target/tools/vpk");
    if !vpk.join("vpk.exe").is_file() {
        run("dotnet", &["tool", "install", "vpk", "--version", PACKER, "--tool-path", &vpk.to_string_lossy()])?;
    }
    let built = build()?;
    let (folder, out) = (root().join("target/ship/files"), root().join("target/installer"));
    for d in [&folder, &out] {
        let _ = fs::remove_dir_all(d);
        fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    fs::copy(&built, folder.join(format!("{name}.exe"))).map_err(|e| e.to_string())?;
    licenses(&folder.join("LICENSES.txt"))?;
    let (dir, main, to) = (folder.to_string_lossy(), format!("{name}.exe"), out.to_string_lossy());
    let mut args = vec![
        "pack",
        "-u",
        &id,
        "-v",
        &version,
        "-p",
        &dir,
        "-e",
        &main,
        "-o",
        &to,
        "--packTitle",
        &name,
        "--packAuthors",
        &name,
        // Which of its own programs the packer adds, not what the app is made for.
        // The 32-bit ones run everywhere and are 3 MB smaller.
        "-r",
        "win-x86",
        "--shortcuts",
        "StartMenuRoot",
    ];
    args.push("--skip-updates");
    let icon = root().join("assets/app.ico");
    let icon = icon.is_file().then(|| icon.to_string_lossy().to_string());
    if let Some(i) = &icon {
        args.extend(["-i", i]);
    }
    let sign = env::var("APP_SIGN").ok();
    match &sign {
        Some(s) => args.extend(["-n", s]),
        None => println!("NOT SIGNED: Windows will warn about this installer. Set APP_SIGN to sign it."),
    }
    run(&vpk.join("vpk.exe").to_string_lossy(), &args)?;
    let mut over = false;
    for f in fs::read_dir(&out).map_err(|e| e.to_string())?.flatten() {
        let mb = f.metadata().map_err(|e| e.to_string())?.len() as f64 / 1_048_576.0;
        let file = f.file_name().to_string_lossy().to_string();
        println!("{mb:6.1} MB  {file}");
        over |= file.ends_with("Setup.exe") && mb > 20.0;
    }
    if over {
        println!("OVER BUDGET: the installer should be 20 MB or less");
    }
    Ok(())
}

/// Turns `app+0x1234` from a crash report into lines of code.
fn address(all: &[String]) -> Res {
    let version = read_const("Cargo.toml", "version = \"")?;
    let exe = root().join(format!("target/symbols/{version}.exe"));
    let exe = exe.to_string_lossy();
    // Addresses in the file start at the place the program would like to have.
    let out = Command::new("objdump").args(["-p", &exe]).output().map_err(|e| format!("objdump: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let base = text
        .lines()
        .find_map(|l| l.strip_prefix("ImageBase"))
        .and_then(|b| u64::from_str_radix(b.trim(), 16).ok())
        .ok_or(format!("{exe} cannot be read"))?;
    let mut args: Vec<String> = ["-f", "-C", "-i", "-p", "-e", &exe].map(Into::into).to_vec();
    for a in all {
        let n =
            u64::from_str_radix(a.trim_start_matches("app+").trim_start_matches("0x"), 16).map_err(|_| format!("{a} is not an address"))?;
        // The frame says where it goes on. The call is right before that.
        args.push(format!("{:#x}", base + n.saturating_sub(1)));
    }
    run("addr2line", &args.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Everything in the budgets that `bench` does not measure. Needs the LocalDB
/// instance `SqlStudioDev` with `SqlStudioMany`, which `cargo xtask seed` makes.
fn measure() -> Res {
    let exe = build()?;
    let out = env::temp_dir().join(format!("app-measure-{}.txt", std::process::id()));
    let server = server();
    // Not the data of whoever works here.
    let data = env::temp_dir().join(format!("app-measure-{}", std::process::id()));
    fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    let load = cpu_load();
    let s = Command::new(exe)
        .args(["-S", &server, "-d", "SqlStudioMany", "-measure"])
        .arg(&out)
        .env("LOCALAPPDATA", &data)
        .status()
        .map_err(|e| e.to_string())?;
    let text = fs::read_to_string(&out).map_err(|e| format!("no result from the app ({s}): {e}"))?;
    // What the window was doing in every long wait. `cargo xtask where` reads the
    // addresses.
    let (stalls, kept) = (out.with_extension("stalls"), root().join("target/measure.stalls"));
    let long = fs::read_to_string(&stalls).unwrap_or_default();
    let _ = (fs::copy(&stalls, &kept), fs::remove_file(&stalls), fs::remove_file(&out), fs::remove_dir_all(&data));
    println!("{:<32}{:>8}{:>10}{:>10}{:>10}{:>10}{:>10}", "milliseconds", "times", "median", "p95", "p99", "worst", "budget");
    let mut over = vec![];
    for l in text.lines() {
        let p: Vec<&str> = l.split('|').collect();
        if p.len() < 7 {
            return Err(l.replace('|', ": "));
        }
        println!("{:<32}{:>8}{:>10}{:>10}{:>10}{:>10}{:>10}", p[0], p[1], p[2], p[3], p[4], p[5], p[6].replace("NaN", "-"));
        if let (Ok(p99), Ok(budget)) = (p[4].parse::<f64>(), p[6].parse::<f64>())
            && p99 > budget
        {
            over.push(p[0]);
        }
    }
    let mut long: Vec<&str> = long.lines().filter(|l| !l.starts_with(' ')).collect();
    let milliseconds = |l: &str| l.split(' ').next().and_then(|n| n.parse::<f64>().ok()).unwrap_or(0.0);
    long.sort_by(|a, b| milliseconds(b).total_cmp(&milliseconds(a)));
    println!("Longest waits; the code behind them is in {}:", kept.display());
    long.iter().take(8).for_each(|l| println!("  {l}"));
    println!("Other programs were using {load}% of the CPU.");
    if over.is_empty() { Ok(()) } else { Err(format!("OVER BUDGET: {}", over.join(", "))) }
}
