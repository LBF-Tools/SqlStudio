//! Asks a server whether it still reads scripts after they were formatted.
//! usage: cargo run -p meta --example parse -- <server> <files>
use meta::Server;
use tds::{Encryption, Options};
#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Options::new(&a[0]);
    o.encryption = Encryption::Optional;
    let s = Server::new(o, None);
    let (mut same, mut worse) = (0, 0);
    for f in &a[1..] {
        let Ok(old) = std::fs::read_to_string(f) else { continue };
        let old = old.trim_start_matches('\u{feff}').to_string();
        let Ok(new) = tsql::format(&old, 0) else { continue };
        let texts = async |sql: &str| {
            let found = s.check("master", sql).await.unwrap();
            found.into_iter().map(|m| m.text.to_lowercase()).collect::<Vec<_>>()
        };
        let (before, after) = (texts(&old).await, texts(&new).await);
        if before == after {
            same += 1;
        } else {
            worse += 1;
            println!("{f}\n  before {before:?}\n  after  {after:?}");
        }
    }
    println!("{same} scripts read the same, {worse} differ");
}
