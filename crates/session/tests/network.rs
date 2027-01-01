//! A network that fails. LocalDB has none, so a relay stands before it: the app
//! speaks TCP to the relay, and the test cuts the line or lets it go silent.
use session::{Engine, Outcome, Script, Session, Update};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tds::{Encryption, Options};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc::UnboundedReceiver, watch};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Line {
    Works,
    /// Nothing arrives any more, and nobody says so.
    Silent,
    Cut,
}

struct Relay {
    port: u16,
    line: watch::Sender<Line>,
    _runtime: tokio::runtime::Runtime,
}

/// The pipe of a LocalDB instance, or nothing for another server.
fn pipe() -> Option<String> {
    let server = std::env::var("TEST_SQL_SERVER").unwrap_or(r"(localdb)\SqlStudioDev".into());
    let instance = server.to_ascii_lowercase().strip_prefix(r"(localdb)\")?.to_string();
    let tool = |what: &str| std::process::Command::new("sqllocaldb").args([what, &instance]).output().ok();
    tool("start")?;
    let said = String::from_utf8_lossy(&tool("info")?.stdout).into_owned();
    let at = said.find(r"\\.\pipe\")?;
    Some(said[at..].split_whitespace().next()?.to_string())
}

async fn dial(pipe: &str) -> std::io::Result<NamedPipeClient> {
    const BUSY: i32 = 231;
    loop {
        match ClientOptions::new().open(pipe) {
            Err(e) if e.raw_os_error() == Some(BUSY) => tokio::time::sleep(Duration::from_millis(20)).await,
            other => return other,
        }
    }
}

/// One packet. The pipe takes messages, and the server hangs up unless each is exactly
/// one packet of its protocol, or one record of TLS.
async fn packet(from: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Vec<u8>> {
    const TLS: std::ops::RangeInclusive<u8> = 0x14..=0x17;
    let mut all = vec![0; 5];
    from.read_exact(&mut all).await?;
    let number = |at: usize| usize::from(u16::from_be_bytes([all[at], all[at + 1]]));
    let whole = if TLS.contains(&all[0]) { number(3) + 5 } else { number(2) };
    all.resize(whole, 0);
    from.read_exact(&mut all[5..]).await?;
    Ok(all)
}

/// Carries one connection until the line is cut or one side hangs up. What was read
/// while the line is silent waits for it.
async fn carry(client: TcpStream, pipe: Arc<String>, line: watch::Receiver<Line>) -> std::io::Result<()> {
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = tokio::io::split(dial(&pipe).await?);
    let (mut up, mut down, mut cut) = (line.clone(), line.clone(), line);
    let up = async {
        loop {
            let p = packet(&mut from_client).await?;
            drop(up.wait_for(|l| *l != Line::Silent).await);
            to_server.write_all(&p).await?;
        }
    };
    let down = async {
        let mut piece = vec![0; 1 << 16];
        loop {
            let n = from_server.read(&mut piece).await?;
            if n == 0 {
                return Ok(());
            }
            drop(down.wait_for(|l| *l != Line::Silent).await);
            to_client.write_all(&piece[..n]).await?;
        }
    };
    tokio::select! {
        done = up => done,
        done = down => done,
        _ = cut.wait_for(|l| *l == Line::Cut) => Ok(()),
    }
}

impl Relay {
    fn start() -> Option<Self> {
        let pipe = Arc::new(pipe()?);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (line, watched) = watch::channel(Line::Works);
        runtime.spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(carry(client, pipe.clone(), watched.clone()));
            }
        });
        Some(Self { port, line, _runtime: runtime })
    }

    fn options(&self, encryption: Encryption) -> Options {
        let mut o = Options::new(format!("127.0.0.1,{}", self.port));
        (o.database, o.encryption, o.trust_certificate, o.connect_timeout) = ("tempdb".into(), encryption, true, 60);
        o
    }

    fn open(&self, e: &Engine) -> (Session, UnboundedReceiver<Update>) {
        let (s, mut rx) = e.open(self.options(Encryption::Optional), 64 << 20);
        match next(&mut rx) {
            Update::Connected(_) => {}
            other => panic!("{other:?}"),
        }
        (s, rx)
    }

    fn is(&self, line: Line) {
        self.line.send(line).unwrap();
    }
}

fn next(rx: &mut UnboundedReceiver<Update>) -> Update {
    rx.blocking_recv().expect("session ended")
}

fn run(s: &Session, text: &str) {
    assert!(s.run(Script { text: text.into(), ..Default::default() }));
}

fn outcome(rx: &mut UnboundedReceiver<Update>) -> Outcome {
    loop {
        match next(rx) {
            Update::Finished { outcome, .. } => return outcome,
            Update::WentAway => return Outcome::Lost,
            _ => {}
        }
    }
}

fn answer(s: &Session, rx: &mut UnboundedReceiver<Update>, text: &str) -> String {
    run(s, text);
    let mut said = String::new();
    loop {
        match next(rx) {
            Update::Message(n) => said = n.message.text,
            Update::Finished { .. } => return said,
            _ => {}
        }
    }
}

#[test]
fn everything_goes_over_tcp() {
    let Some(relay) = Relay::start() else { return };
    let e = Engine::new().unwrap();
    let (s, mut rx) = relay.open(&e);
    // Many packets in both directions.
    let long = format!("DECLARE @t nvarchar(max) = N'{}'; PRINT LEN(@t)", "ä".repeat(300_000));
    assert_eq!(answer(&s, &mut rx, &long), "300000");
    run(&s, "SELECT TOP (50000) a.*, b.name AS other FROM sys.all_columns a CROSS JOIN sys.all_objects b");
    assert_eq!(outcome(&mut rx), Outcome::Completed);
    run(&s, "WAITFOR DELAY '00:00:20'");
    std::thread::sleep(Duration::from_millis(200));
    s.cancel();
    assert_eq!(outcome(&mut rx), Outcome::Cancelled);
    assert_eq!(answer(&s, &mut rx, "PRINT 'fine'"), "fine");
}

/// LocalDB offers no encryption. Whoever asks for it must not get a connection without.
#[test]
fn a_server_without_encryption_is_refused_if_it_was_asked_for() {
    let Some(relay) = Relay::start() else { return };
    let e = Engine::new().unwrap();
    let (_s, mut rx) = e.open(relay.options(Encryption::Mandatory), 64 << 20);
    let said = format!("{:?}", next(&mut rx));
    assert!(said.contains("ConnectFailed") && said.contains("does not support encryption"), "{said}");
}

#[test]
fn a_cut_line_is_noticed_and_the_next_connection_works() {
    let Some(relay) = Relay::start() else { return };
    let e = Engine::new().unwrap();
    // While nothing happens, while the server works, and while rows arrive.
    for work in ["", "WAITFOR DELAY '00:00:30'", "SELECT a.*, b.name AS other FROM sys.all_columns a CROSS JOIN sys.all_objects b"] {
        relay.is(Line::Works);
        let (s, mut rx) = relay.open(&e);
        if !work.is_empty() {
            run(&s, work);
        }
        std::thread::sleep(Duration::from_millis(300));
        let start = Instant::now();
        relay.is(Line::Cut);
        assert_eq!(outcome(&mut rx), Outcome::Lost, "{work}");
        assert!(start.elapsed() < Duration::from_secs(6), "{work}: {:?}", start.elapsed());
    }
    relay.is(Line::Works);
    let (s, mut rx) = relay.open(&e);
    assert_eq!(answer(&s, &mut rx, "PRINT 'back'"), "back");
}

#[test]
fn a_silent_line_does_not_hold_anybody() {
    let Some(relay) = Relay::start() else { return };
    let e = Engine::new().unwrap();
    // It comes back after a while, as after a short sleep: nothing was lost.
    let (s, mut rx) = relay.open(&e);
    relay.is(Line::Silent);
    run(&s, "PRINT 'late'");
    std::thread::sleep(Duration::from_secs(2));
    assert!(s.is_running());
    relay.is(Line::Works);
    let mut said = String::new();
    loop {
        match next(&mut rx) {
            Update::Message(n) => said = n.message.text,
            Update::Finished { outcome, .. } => break assert_eq!((said.as_str(), outcome), ("late", Outcome::Completed)),
            _ => {}
        }
    }
    // It never comes back. Stop asks the server first, and pressing it again lets go.
    run(&s, "WAITFOR DELAY '00:00:30'");
    std::thread::sleep(Duration::from_millis(300));
    relay.is(Line::Silent);
    s.cancel();
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    s.disconnect();
    assert_eq!(outcome(&mut rx), Outcome::Lost);
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
    relay.is(Line::Works);
    let (s, mut rx) = relay.open(&e);
    assert_eq!(answer(&s, &mut rx, "PRINT 'back'"), "back");
}
