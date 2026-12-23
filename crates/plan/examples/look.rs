//! Prints what is read from plan files. `-q` only says what is wrong.
//! usage: cargo run -p plan --example look -- [-q] <files>
use plan::{Plan, count};
use std::time::Instant;
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let quiet = args.iter().any(|a| a == "-q");
    let (mut files, mut operators, mut ms) = (0, 0, 0.0);
    for f in args.iter().filter(|a| *a != "-q") {
        let Ok(bytes) = std::fs::read(f) else { continue };
        let text = if bytes.starts_with(&[0xFF, 0xFE]) {
            String::from_utf16_lossy(&bytes[2..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>())
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let t = Instant::now();
        let p = match Plan::parse(&text) {
            Ok(p) => p,
            Err(e) => {
                println!("{f}: {e}");
                continue;
            }
        };
        ms += t.elapsed().as_secs_f64() * 1e3;
        files += 1;
        // Nothing may get lost on the way.
        let relops = text.matches("<RelOp ").count();
        let read: usize = p.statements.iter().map(|s| s.nodes.len()).sum();
        operators += read;
        if relops != read || p.broken {
            println!("{f}: {read} of {relops} operators{}", if p.broken { ", broken" } else { "" });
        }
        if quiet {
            continue;
        }
        println!("== {f} ({})", p.build);
        for (n, s) in p.statements.iter().enumerate() {
            let line: String = s.text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect();
            println!(" [{n}] {} cost {:.3} dop {} {:?} {:?}\n     {line}", s.kind, s.cost, s.dop, s.time, s.memory);
            s.findings.iter().for_each(|x| println!("     {:?} {}: {}", x.severity, x.title, x.text));
            s.missing
                .iter()
                .for_each(|m| println!("     missing index {:.0}%: {} ({:?} {:?}) {:?}", m.impact, m.table, m.equal, m.unequal, m.include));
            let l = s.layout();
            for (i, x) in s.nodes.iter().enumerate() {
                let a = x
                    .actual
                    .as_ref()
                    .map(|a| format!(", {} rows, self {} ms of {} ms, x{}", count(a.rows), a.self_elapsed, a.elapsed, count(a.executions)))
                    .unwrap_or_default();
                let o = x.object.as_ref().map(|o| format!(" {} {}", o.title(), o.index)).unwrap_or_default();
                println!(
                    "     {:indent$}{} ({}){o} {:.0}% est {}{a}",
                    "",
                    x.physical,
                    x.logical,
                    x.share * 100.0,
                    count(x.estimated_total()),
                    indent = l.cells[i].0 as usize * 2
                );
                x.findings.iter().for_each(|f| {
                    println!("     {:indent$}  ! {:?} {}: {}", "", f.severity, f.title, f.text, indent = l.cells[i].0 as usize * 2)
                });
            }
        }
    }
    println!("{files} plans, {operators} operators, read in {ms:.1} ms");
}
