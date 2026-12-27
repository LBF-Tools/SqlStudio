//! Makes a database from a script, and a copy of it with our own script of it.
//! tools/smo then lets SMO compare the two.
//! usage: cargo run -p meta --example copy -- <server> <database> <copy> [script.sql]
//! Without a script the first database has to exist. The copy must not exist.
use meta::{Generate, Progress, Server};
use tds::{Cancel, Connection, Encryption, Options};

/// Every filegroup needs a file, which a script cannot know the place of.
const FILES: &str = "DECLARE @f nvarchar(400) = (SELECT REPLACE(physical_name, '.mdf', '_') FROM sys.database_files WHERE file_id = 1), @s nvarchar(max) = N''; \
    SELECT @s += N'ALTER DATABASE CURRENT ADD FILE (NAME = ' + QUOTENAME(N'f_' + g.name) + N', SIZE = 1MB, FILENAME = ''' + @f + g.name + N'.ndf'') TO FILEGROUP ' + QUOTENAME(g.name) + N';' \
    FROM sys.filegroups g WHERE NOT EXISTS (SELECT 1 FROM sys.database_files f WHERE f.data_space_id = g.data_space_id); EXEC(@s)";

async fn run(c: &mut Connection, script: &str) {
    for b in tsql::batches(script, &tsql::lex(script)) {
        let sql = &script[b.text];
        if let Err(e) = c.run_quietly(sql, &Cancel::default()).await {
            panic!("{e}\nin: {}", sql.trim());
        }
        if sql.contains("ADD FILEGROUP") {
            c.run_quietly(FILES, &Cancel::default()).await.unwrap();
        }
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let [_, server, from, to, ..] = a.as_slice() else { panic!("usage: copy <server> <database> <copy> [script.sql]") };
    let mut o = Options::new(server);
    (o.encryption, o.connect_timeout) = (Encryption::Optional, 60);
    let mut c = Connection::connect(&o, &Cancel::default(), |_| {}).await.unwrap();
    if let Some(file) = a.get(4) {
        let script = std::fs::read_to_string(file).unwrap();
        run(&mut c, &format!("CREATE DATABASE {from}\nGO\nALTER DATABASE {from} SET RECOVERY SIMPLE\nGO\nUSE {from}\nGO\n{script}")).await;
    }
    let s = Server::new(o, None);
    let catalog = s.catalog(from, None).await.unwrap();
    let mut out = vec![];
    s.generate(from, &catalog, catalog.objects(), Generate::default(), &mut out, &Progress::default()).await.unwrap();
    let script = String::from_utf8(out).unwrap();
    script.lines().filter(|l| l.starts_with("-- not scripted")).for_each(|l| println!("{l}"));
    run(&mut c, &format!("USE master\nGO\nCREATE DATABASE {to}\nGO\nALTER DATABASE {to} SET RECOVERY SIMPLE\nGO\nUSE {to}")).await;
    let groups = "SELECT name FROM sys.filegroups WHERE is_default = 0";
    let events = c.run_quietly(&format!("USE {from}; {groups}; USE {to}"), &Cancel::default()).await.unwrap();
    let set = events.into_iter().find_map(|e| if let tds::Event::Results(s) = e { Some(s) } else { None }).unwrap();
    for r in 0..set.rows() {
        let name = set.full_text(r, 0).unwrap().unwrap();
        run(&mut c, &format!("ALTER DATABASE CURRENT ADD FILEGROUP [{name}]")).await;
    }
    run(&mut c, &script.replace(from.as_str(), to)).await;
    println!("{} objects copied from {from} to {to}", catalog.objects().len());
}
