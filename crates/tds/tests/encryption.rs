//! Encrypted connections. LocalDB offers none, so these need `TEST_SQL_SERVER`.
//!
//! `TEST_SQL_CERTIFICATE` says that the server has a certificate which this computer
//! trusts. Without it, the server shows one that it made up itself.
use tds::{Auth, Cancel, Connection, Encryption, Error, Event, Options};

fn options(encryption: Encryption, trust: bool) -> Options {
    let mut o = Options::new(std::env::var("TEST_SQL_SERVER").expect("TEST_SQL_SERVER names a server"));
    if let (Ok(user), Ok(password)) = (std::env::var("TEST_SQL_USER"), std::env::var("TEST_SQL_PASSWORD")) {
        o.auth = Auth::Sql { user, password };
    }
    (o.database, o.encryption, o.trust_certificate, o.connect_timeout) = ("tempdb".into(), encryption, trust, 60);
    o
}

/// What we believe, what the server says, its version, and that a large answer arrives whole.
async fn ask(o: &Options) -> Result<(bool, String, u8), Error> {
    let mut c = Connection::connect(o, &Cancel::default(), |_| {}).await?;
    let sql = "SELECT encrypt_option, net_transport, REPLICATE(CONVERT(varchar(max), 'x'), 3000000) FROM sys.dm_exec_connections WHERE session_id = @@SPID";
    let e = c.run_quietly(sql, &Cancel::default()).await?;
    let Some(Event::Results(s)) = e.into_iter().find(|e| matches!(e, Event::Results(_))) else { panic!("no answer") };
    let text = |i| s.full_text(0, i).unwrap().unwrap();
    assert_eq!((text(1).as_str(), text(2).len()), ("TCP", 3_000_000));
    let got = (c.is_encrypted(), text(0), c.server_version().unwrap().0);
    c.close().await;
    Ok(got)
}

#[tokio::test]
#[ignore = "needs a server that encrypts, which LocalDB does not, see TEST_SQL_SERVER"]
async fn what_was_asked_for_is_what_is_encrypted() {
    let known = std::env::var_os("TEST_SQL_CERTIFICATE").is_some();
    let optional = ask(&options(Encryption::Optional, false)).await.unwrap();
    let trusting = ask(&options(Encryption::Mandatory, true)).await.unwrap();
    let careful = ask(&options(Encryption::Mandatory, false)).await;
    let strict = ask(&options(Encryption::Strict, false)).await;
    println!("{optional:?}\n{trusting:?}\n{careful:?}\n{strict:?}");
    assert_eq!((optional.0, optional.1.as_str()), (false, "FALSE"));
    assert_eq!((trusting.0, trusting.1.as_str()), (true, "TRUE"));
    // A certificate that nobody vouches for is no reason to send anything.
    if known {
        assert!(careful.unwrap().0);
    } else {
        assert!(matches!(careful, Err(Error::Tls(_))), "{careful:?}");
    }
    // It came with SQL Server 2022, and always looks at the certificate.
    if known && optional.2 >= 16 {
        assert!(strict.unwrap().0);
    } else {
        assert!(strict.is_err());
    }
}
