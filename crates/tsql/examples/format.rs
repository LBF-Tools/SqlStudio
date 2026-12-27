//! Formats scripts and checks that nothing but the layout changed.
//! With one file and `-p`, prints the result.
use std::time::Instant;
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let print = args.iter().any(|a| a == "-p");
    let (mut files, mut refused, mut again) = (0, 0, 0);
    for f in args.iter().filter(|a| *a != "-p") {
        let Ok(src) = std::fs::read_to_string(f) else { continue };
        files += 1;
        let t = Instant::now();
        match tsql::format(&src, 0) {
            Ok(out) => {
                let ms = t.elapsed().as_secs_f64() * 1e3;
                if print {
                    print!("{out}");
                } else if src.len() > 100_000 {
                    println!("{f}: {} kB in {ms:.0} ms", src.len() / 1000);
                }
                let twice = tsql::format(&out, 0);
                if twice.as_ref() != Ok(&out) {
                    again += 1;
                    let line = twice.map_or(0, |t| out.lines().zip(t.lines()).take_while(|(a, b)| a == b).count());
                    println!("{f}: changes again at line {}", line + 1);
                }
            }
            Err(e) => {
                refused += 1;
                if let tsql::Refused::Changed(at) = e {
                    let from = (0..=at.saturating_sub(50)).rev().find(|i| src.is_char_boundary(*i)).unwrap_or(0);
                    println!("{f}: {:?}", src[from..].chars().take(100).collect::<String>());
                } else {
                    println!("{f}: {e:?}");
                }
            }
        }
    }
    eprintln!("{files} files, {refused} refused, {again} not stable");
}
