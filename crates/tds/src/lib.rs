//! SQL Server connections for query windows.
//!
//! Everything a query produces is reported in order through one callback, and
//! rows go straight from the wire into a [`results::ResultSet`].

mod options;
mod sink;

pub use options::{Auth, Encryption, Options, ParseError};

use mssql_tds::connection::client_context::{ClientContext, TdsAuthenticationMethod};
use mssql_tds::connection::tds_client::{
    BatchErrorMode, BufferedRowPoll, ExecuteOptions, InfoListener, ResultSet as _, StatementResult, TdsClient,
};
use mssql_tds::connection_provider::tds_connection_provider::TdsConnectionProvider;
use mssql_tds::core::{CancelHandle, EncryptionSetting};
use mssql_tds::error::Error as Driver;
use results::{ResultSet, Storage};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Rows become visible at least this often while a query streams.
const PUBLISH_EVERY: Duration = Duration::from_millis(15);
/// The server confirms a cancel only after undoing the statement's work, which
/// can take a while. Giving up earlier would throw the connection away.
const CONFIRM_CANCEL_SECONDS: u32 = 120;
/// SQL Server ignores a cancel that arrives before it has begun the batch, and
/// then runs the batch to its end. Measured on LocalDB 2025.
const EARLIEST_CANCEL: Duration = Duration::from_millis(50);

/// Something the server sent, in the order it arrived.
#[derive(Clone, Debug)]
pub enum Event {
    /// A result set has started. Rows appear in it as they arrive.
    Results(Arc<ResultSet>),
    RowsAffected(u64),
    Message(Message),
}

/// `PRINT` output, a warning or an error.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Message {
    pub number: u32,
    /// 0 to 10 is information, 11 and up is an error.
    pub severity: i32,
    pub state: u8,
    pub procedure: Option<String>,
    /// Line in the batch, or in the procedure if there is one.
    pub line: Option<i32>,
    pub text: String,
}

impl Message {
    pub fn is_error(&self) -> bool {
        self.severity > 10
    }
}

#[derive(Debug)]
pub enum Error {
    /// The server refused, for example a failed login.
    Server(Vec<Message>),
    /// The encrypted connection could not be set up, often an untrusted certificate.
    Tls(String),
    /// The user cancelled. The connection may still be usable.
    Cancelled,
    /// The network or the protocol failed.
    Connection(String),
    /// Results could not be written to the temp file.
    Disk(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Server(m) => f.write_str(&m.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join("\n")),
            Error::Tls(e) => write!(f, "Could not set up an encrypted connection: {e}"),
            Error::Cancelled => f.write_str("Query was cancelled."),
            Error::Connection(e) => f.write_str(e),
            Error::Disk(e) => write!(f, "Could not write results to the temp folder: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Driver> for Error {
    fn from(e: Driver) -> Self {
        match e {
            Driver::SqlServerError { diagnostics } => Error::Server(
                diagnostics
                    .errors
                    .into_iter()
                    .map(|e| Message {
                        number: e.number,
                        severity: e.class,
                        state: e.state,
                        procedure: e.proc_name.filter(|p| !p.is_empty()),
                        line: e.line_number,
                        text: e.message,
                    })
                    .collect(),
            ),
            Driver::OperationCancelledError(_) => Error::Cancelled,
            Driver::TlsHandshakeError { source, .. } => Error::Tls(source.to_string()),
            e => Error::Connection(e.to_string()),
        }
    }
}

/// Stops a running query from any thread. One request, one query: make a new
/// one for the next.
#[derive(Clone, Debug)]
pub struct Cancel(watch::Sender<bool>);

impl Default for Cancel {
    fn default() -> Self {
        Self(watch::Sender::new(false))
    }
}

impl Cancel {
    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    /// Passes the request on to the driver, but not before `earliest`.
    fn forward(&self, earliest: Instant) -> Forward {
        let mut handle = CancelHandle::new();
        handle.set_cancel_timeout_secs(CONFIRM_CANCEL_SECONDS);
        let handle = Arc::new(handle);
        let (mut request, driver) = (self.0.subscribe(), handle.clone());
        // Its own task: a query that streams rows may not pause to look.
        let task = tokio::spawn(async move {
            if request.wait_for(|c| *c).await.is_ok() {
                tokio::time::sleep_until(earliest.into()).await;
                driver.cancel();
            }
        });
        Forward { handle, task }
    }
}

struct Forward {
    handle: Arc<CancelHandle>,
    task: JoinHandle<()>,
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type Emit = Arc<dyn Fn(Event) + Send + Sync>;

/// One dedicated, never pooled session.
pub struct Connection {
    client: TdsClient,
    emit: Emit,
}

impl Connection {
    /// Connects and applies the same session settings as SSMS. `emit` is called
    /// on the network task, so it must not block.
    pub async fn connect(o: &Options, cancel: &Cancel, emit: impl Fn(Event) + Send + Sync + 'static) -> Result<Self, Error> {
        let mut c = ClientContext::default();
        match &o.auth {
            Auth::Windows => c.tds_authentication_method = TdsAuthenticationMethod::SSPI,
            Auth::Sql { user, password } => {
                c.tds_authentication_method = TdsAuthenticationMethod::Password;
                c.user_name.clone_from(user);
                c.password.clone_from(password);
            }
        }
        c.database.clone_from(&o.database);
        c.application_name.clone_from(&o.application);
        c.connect_timeout = o.connect_timeout;
        // A silent reconnect would lose temp tables, settings and transactions.
        c.connect_retry_count = 0;
        // Set explicitly: the driver's default is Strict, which older servers refuse.
        c.encryption_options.mode = match o.encryption {
            Encryption::Optional => EncryptionSetting::PreferOff,
            Encryption::Mandatory => EncryptionSetting::Required,
            Encryption::Strict => EncryptionSetting::Strict,
        };
        c.encryption_options.trust_server_certificate = o.trust_certificate;
        let connecting = cancel.forward(Instant::now());
        let mut client = TdsConnectionProvider {}.create_client(c, &o.server, Some(&connecting.handle)).await?;
        client.execute(SESSION_SETTINGS.into(), ()).await?;
        client.close_query().await?;

        let emit: Emit = Arc::new(emit);
        let live = emit.clone();
        client.set_info_listener(Some(InfoListener::new(move |m| {
            // "Changed database context" and "Changed language": SSMS hides them too.
            if !matches!(m.number, 5701 | 5703) {
                live(Event::Message(Message {
                    number: m.number,
                    severity: m.class,
                    state: m.state,
                    procedure: m.proc_name.clone().filter(|p| !p.is_empty()),
                    line: m.line_number,
                    text: m.message.clone(),
                }));
            }
        })));
        Ok(Self { client, emit })
    }

    /// Runs one batch to its end. Errors inside the batch are events, because
    /// later statements still run; `Err` means the batch could not finish.
    pub async fn run(&mut self, sql: &str, cancel: &Cancel, storage: &Arc<Storage>) -> Result<(), Error> {
        let r = self.run_batch(sql, cancel, storage).await;
        if let Err(Error::Disk(_)) = r {
            // The rest of the results have nowhere to go.
            let _ = self.client.cancel_query(5).await;
        }
        r
    }

    async fn run_batch(&mut self, sql: &str, cancel: &Cancel, storage: &Arc<Storage>) -> Result<(), Error> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let cancel = cancel.forward(Instant::now() + EARLIEST_CANCEL);
        let options = ExecuteOptions { cancel: Some(&cancel.handle), on_error: BatchErrorMode::Continue, ..Default::default() };
        let mut next = self.client.execute(sql.into(), options).await;
        loop {
            match next {
                Ok(StatementResult::End) => return Ok(()),
                Ok(StatementResult::NoRows { rows_affected }) => {
                    if let Some(n) = rows_affected {
                        (self.emit)(Event::RowsAffected(n));
                    }
                }
                Ok(StatementResult::Rows) => self.read_rows(storage).await?,
                Err(e) => self.statement_error(e)?,
            }
            next = self.client.advance().await;
        }
    }

    /// Reports an error the batch survives, or returns one it does not.
    fn statement_error(&self, e: Driver) -> Result<(), Error> {
        let open = self.client.has_open_batch();
        match e.into() {
            Error::Server(messages) => {
                messages.into_iter().for_each(|m| (self.emit)(Event::Message(m)));
                if open { Ok(()) } else { self.ended() }
            }
            e => Err(e),
        }
    }

    /// The batch stopped at a server error. That is only fatal if the
    /// connection went with it.
    fn ended(&self) -> Result<(), Error> {
        if self.is_dead() { Err(Error::Connection("The server closed the connection.".into())) } else { Ok(()) }
    }

    async fn read_rows(&mut self, storage: &Arc<Storage>) -> Result<(), Error> {
        let columns = self.client.get_metadata().iter().map(sink::column).collect();
        let (set, writer) = ResultSet::new(columns, storage.clone());
        (self.emit)(Event::Results(set.clone()));
        let mut sink = sink::Sink::new(writer);
        let mut published = Instant::now();
        let failed = loop {
            // Rows already received are decoded without going back to the runtime.
            let row = match self.client.try_next_buffered_row_into(&mut sink) {
                Ok(BufferedRowPoll::Complete) => Ok(true),
                Ok(BufferedRowPoll::Partial) => self.client.finish_row_into(&mut sink).await.map(|()| true),
                Ok(BufferedRowPoll::Exhausted) => Ok(false),
                Ok(BufferedRowPoll::Pending) => {
                    // About to wait for the network, so show what there is.
                    if set.rows() == 0 || published.elapsed() >= PUBLISH_EVERY {
                        sink.publish().map_err(Error::Disk)?;
                        published = Instant::now();
                    }
                    self.client.next_row_into(&mut sink).await
                }
                Err(e) => Err(e),
            };
            if let Some(e) = sink.take_error() {
                return Err(Error::Disk(e));
            }
            match row {
                Ok(true) => {}
                Ok(false) => break None,
                Err(e) => break Some(e),
            }
        };
        drop(sink); // publishes the last rows and marks the set finished
        if let Some(e) = failed {
            return self.statement_error(e);
        }
        // Absent under SET NOCOUNT ON.
        if let Some(n) = self.client.last_result_row_count() {
            (self.emit)(Event::RowsAffected(n));
        }
        Ok(())
    }

    pub fn database(&self) -> &str {
        self.client.database()
    }

    /// A hint; confirm with `@@TRANCOUNT` before acting on it.
    pub fn in_transaction(&self) -> bool {
        self.client.has_active_transaction()
    }

    pub fn is_dead(&self) -> bool {
        self.client.is_connection_dead()
    }

    pub fn is_encrypted(&self) -> bool {
        self.client.is_encrypted()
    }

    /// Major, minor and build, for example `(17, 0, 5075)`.
    pub fn server_version(&self) -> Option<(u8, u8, u16)> {
        self.client.server_version().map(|v| (v.major, v.minor, v.build))
    }

    pub async fn close(mut self) {
        let _ = self.client.close_connection().await;
    }
}

/// What SSMS sets on every query window. `ARITHABORT ON` matters most: it
/// decides which cached plan a query gets.
const SESSION_SETTINGS: &str = "SET ROWCOUNT 0; SET TEXTSIZE 2147483647; SET NOCOUNT OFF; SET CONCAT_NULL_YIELDS_NULL ON; \
    SET ARITHABORT ON; SET LOCK_TIMEOUT -1; SET QUERY_GOVERNOR_COST_LIMIT 0; SET DEADLOCK_PRIORITY NORMAL; \
    SET TRANSACTION ISOLATION LEVEL READ COMMITTED; SET ANSI_NULLS ON; SET ANSI_NULL_DFLT_ON ON; SET ANSI_PADDING ON; \
    SET ANSI_WARNINGS ON; SET CURSOR_CLOSE_ON_COMMIT OFF; SET IMPLICIT_TRANSACTIONS OFF; SET QUOTED_IDENTIFIER ON;";
