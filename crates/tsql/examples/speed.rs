//! Times lexing, splitting and completion on real scripts.
//! usage: cargo run --release -p tsql --example speed -- <file>...
use std::time::Instant;
use tsql::{Kind, Token, batches, complete, lex, statements};

fn best<T>(n: usize, mut f: impl FnMut() -> T) -> f64 {
    (0..n)
        .map(|_| {
            let t = Instant::now();
            std::hint::black_box(f());
            t.elapsed().as_secs_f64() * 1e3
        })
        .fold(f64::MAX, f64::min)
}

fn main() {
    println!(
        "{:<24} {:>8} {:>8} {:>6} {:>9} {:>9} {:>10} {:>10}",
        "file", "KB", "tokens", "stmts", "lex ms", "split ms", "caret p50", "caret max"
    );
    for path in std::env::args().skip(1) {
        let bytes = std::fs::read(&path).expect("readable file");
        let src = String::from_utf8_lossy(&bytes).into_owned();
        let all = lex(&src);
        let code: Vec<Token> = all.iter().copied().filter(|t| t.kind != Kind::Comment).collect();
        let stmts = statements(&src, &code);
        // Full analysis at 60 evenly spaced places.
        let mut at: Vec<f64> = (1..=60)
            .map(|i| code[code.len() * i / 61].end as usize)
            .map(|c| {
                let t = Instant::now();
                std::hint::black_box(complete(&src, c));
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        at.sort_by(f64::total_cmp);
        let name = std::path::Path::new(&path).file_name().unwrap().to_string_lossy().into_owned();
        println!(
            "{name:<24} {:>8} {:>8} {:>6} {:>9.2} {:>9.2} {:>10.2} {:>10.2}   batches {}",
            src.len() / 1024,
            all.len(),
            stmts.len(),
            best(20, || lex(&src)),
            best(20, || statements(&src, &code)),
            at[30],
            at[59],
            batches(&src, &all).len()
        );
    }
}
