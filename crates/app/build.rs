//! Tells the program which commit it was made from, for reports, and gives it its icon.
use std::path::Path;
use std::process::Command;
fn main() {
    let git = Command::new("git").args(["describe", "--always", "--dirty"]).output();
    let commit = git.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    println!("cargo:rustc-env=APP_COMMIT={commit}");
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/logs/HEAD");
    icon();
}

/// Number 1 is the one that Explorer, the taskbar and the window look for. `windres`
/// comes with the compiler for C that some libraries need anyway.
fn icon() {
    let icon = Path::new("../../assets/app.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let (Ok(icon), Ok(out)) = (std::path::absolute(icon), std::env::var("OUT_DIR")) else { return };
    let (list, object) = (Path::new(&out).join("icon.rc"), Path::new(&out).join("icon.o"));
    let text = format!("1 ICON \"{}\"\n", icon.display().to_string().replace('\\', "/"));
    let made = std::fs::write(&list, text).is_ok() && Command::new("windres").arg(&list).arg(&object).status().is_ok_and(|s| s.success());
    if made {
        println!("cargo:rustc-link-arg-bins={}", object.display());
    } else {
        println!("cargo:warning=The program gets no icon, because windres could not make one.");
    }
}
