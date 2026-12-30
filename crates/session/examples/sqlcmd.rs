//! Runs files as SQLCMD mode does and writes what comes back, for comparing with `sqlcmd` itself:
//! `cargo run -p session --example sqlcmd -- <server> <files>`, beside `sqlcmd -S <server> -d tempdb -W -h -1 -i <file>`.
use session::{Engine, Script, Step, Update};
use std::path::Path;
use tds::{Encryption, Options};
use tsql::sqlcmd::{self, Outside};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Options::new(&args[0]);
    (o.database, o.encryption) = ("tempdb".into(), Encryption::Optional);
    let e = Engine::new().unwrap();
    for name in &args[1..] {
        println!("== {}", Path::new(name).file_stem().unwrap().to_string_lossy());
        let folder = Path::new(name).parent().unwrap().to_path_buf();
        let file = |n: &str, _: Option<&str>| {
            let text = std::fs::read_to_string(folder.join(n)).map_err(|e| e.to_string())?;
            Ok((n.into(), text))
        };
        let text = std::fs::read_to_string(name).unwrap();
        let variable = |n: &str| std::env::var(n).ok();
        let steps = match sqlcmd::read(&text, 0, "", &Outside { variable: &variable, file: &file }) {
            Ok(s) => s,
            Err(p) => {
                println!("REFUSED line {}: {}", p.at.line + 1, p.text);
                continue;
            }
        };
        let step = |s| match s {
            sqlcmd::Step::Run(p) => Step::Run(p),
            sqlcmd::Step::OnError { exit } => Step::OnError { exit },
            sqlcmd::Step::Connect { server, at, .. } => {
                Step::Connect { name: server.clone(), options: Box::new(Options { server, database: String::new(), ..o.clone() }), at }
            }
        };
        let (s, mut rx) = e.open(o.clone(), 64 << 20);
        let steps = steps.into_iter().map(step).collect();
        assert!(s.run(Script { text, first_line: Some(0), steps: Some(steps), ..Default::default() }));
        loop {
            match rx.blocking_recv().expect("session ended") {
                Update::Results(r) => {
                    while !r.is_finished() {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    for row in 0..r.rows() {
                        let cells = (0..r.columns().len()).map(|c| r.full_text(row, c).unwrap().unwrap_or("NULL".into()));
                        println!("{}", cells.collect::<Vec<_>>().join(" "));
                    }
                }
                Update::Message(n) if n.message.number != 0 || !n.message.is_error() => match n.heading() {
                    Some(_) => println!("Msg {}, Line {}: {}", n.message.number, n.message.line.unwrap_or(0), n.message.text),
                    None => println!("{}", n.message.text),
                },
                Update::Message(n) => println!("OURS: {}", n.message.text),
                Update::Finished { .. } => break,
                _ => {}
            }
        }
    }
}
