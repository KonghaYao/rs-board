use crate::{Attachment, BoardError, http};
#[cfg(feature = "local")]
use crate::{By, LocalBoard, core::Request};
use serde_json::Value;
use std::fmt;

/// Errors from either transport. Match a board error by its stable code, not its text.
#[derive(Debug)]
pub enum Error {
    /// A board rejected an operation. The protocol error includes status and details.
    Board(BoardError),
    /// HTTP, connection, or client setup failure.
    Transport(anyhow::Error),
    /// A response could not be decoded into the requested model.
    Decode(serde_json::Error),
}

impl Error {
    /// The board's machine-readable error code, if a board returned the error.
    pub fn code(&self) -> Option<&str> {
        self.board_error().map(|err| err.code.as_str())
    }

    /// HTTP-compatible status for board errors in both modes.
    pub fn status(&self) -> Option<u16> {
        self.board_error().map(|err| err.status)
    }

    pub fn board_error(&self) -> Option<&BoardError> {
        match self {
            Self::Board(err) => Some(err),
            _ => None,
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Board(e) => e.fmt(f),
            Self::Transport(e) => e.fmt(f),
            Self::Decode(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(match self {
            Self::Board(e) => e,
            Self::Transport(e) => e.as_ref(),
            Self::Decode(e) => e,
        })
    }
}
impl From<BoardError> for Error {
    fn from(e: BoardError) -> Self {
        Self::Board(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Decode(e)
    }
}
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast::<Self>() {
            Ok(err) => err,
            Err(e) => e
                .downcast::<BoardError>()
                .map_or_else(Self::Transport, Self::Board),
        }
    }
}

/// Result shared by message, attachment and task operations.
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn part(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Cloneable session. Clones share a connection pool or the same in-process store.
#[derive(Clone)]
pub struct Client(Transport);

#[derive(Clone)]
enum Transport {
    Http(http::Board),
    #[cfg(feature = "local")]
    Local {
        board: LocalBoard,
        identity: LocalIdentity,
    },
}

impl From<http::Board> for Client {
    fn from(board: http::Board) -> Self {
        Self(Transport::Http(board))
    }
}

impl Client {
    /// Connect to an API root such as `http://127.0.0.1:4100/api/board`.
    pub fn new(url: &str, token: Option<String>) -> Result<Self> {
        Ok(http::Board::new(url, token)?.into())
    }

    /// Use BOARD_URL, BOARD_PROFILE and BOARD_TOKEN or the local CLI credential.
    ///
    /// Local credential lookup performs asynchronous file I/O on the caller's
    /// runtime; invalid or missing credential files are treated as absent.
    pub async fn from_env() -> Result<Self> {
        Ok(http::Board::from_env().await?.into())
    }

    /// Reuse an existing HTTP pool, profile and credentials with the low-level API.
    pub fn http(&self) -> Option<&http::Board> {
        match &self.0 {
            Transport::Http(board) => Some(board),
            #[cfg(feature = "local")]
            Transport::Local { .. } => None,
        }
    }

    /// A handle for another profile of this principal. The original handle is unchanged.
    pub fn as_profile(&self, profile: &str) -> Self {
        match &self.0 {
            Transport::Http(b) => b.as_profile(profile).into(),
            #[cfg(feature = "local")]
            Transport::Local { board, identity } => {
                Self::local_as(board.clone(), &identity.principal, Some(profile))
            }
        }
    }

    /// Read a JSON endpoint relative to the board API, including any query string.
    pub async fn get(&self, path: &str) -> Result<Value> {
        match &self.0 {
            Transport::Http(board) => Ok(board.get(path).await?),
            #[cfg(feature = "local")]
            Transport::Local { board, identity } => {
                Ok(board.request(identity.request("GET", path)?).await?)
            }
        }
    }

    /// Send a JSON command relative to the board API.
    pub async fn send(&self, path: &str, body: Value) -> Result<Value> {
        match &self.0 {
            Transport::Http(board) => Ok(board.send(path, body).await?),
            #[cfg(feature = "local")]
            Transport::Local { board, identity } => Ok(board
                .request(identity.request("POST", path)?.with_body(body))
                .await?),
        }
    }

    /// Upload bytes and retain the returned attachment for use with [`crate::Post`].
    pub async fn upload(&self, name: &str, media_type: &str, data: Vec<u8>) -> Result<Attachment> {
        match &self.0 {
            Transport::Http(b) => Ok(serde_json::from_value(
                b.upload(name, media_type, data).await?,
            )?),
            #[cfg(feature = "local")]
            Transport::Local { board, identity } => Ok(board
                .upload(&identity.by()?, name, media_type, data)
                .await?),
        }
    }

    /// Return an attachment's bytes as the current caller.
    pub async fn download(&self, id: &str) -> Result<Vec<u8>> {
        match &self.0 {
            Transport::Http(b) => Ok(b.download(id).await?),
            #[cfg(feature = "local")]
            Transport::Local { board, identity } => Ok(board.download(&identity.by()?, id).await?),
        }
    }
}

#[cfg(feature = "local")]
#[derive(Clone)]
struct LocalIdentity {
    principal: String,
    profile: Option<String>,
}

#[cfg(feature = "local")]
impl LocalIdentity {
    fn by(&self) -> Result<By> {
        let name = self
            .profile
            .as_deref()
            .map(crate::server::profile_name)
            .transpose()?;
        Ok(By::new(&self.principal, name.as_deref()))
    }

    fn request(&self, method: &str, path: &str) -> Result<Request> {
        let mut request = Request::new(method, path);
        let path = percent_encoding::percent_decode_str(request.path.trim_matches('/'))
            .decode_utf8_lossy();
        request.path = format!("/{path}");
        request.by = self.by()?;
        if let Some(profile) = &self.profile {
            request.headers["x-board-profile"] = serde_json::json!(profile);
        }
        Ok(request)
    }
}

#[cfg(feature = "local")]
impl From<LocalBoard> for Client {
    fn from(board: LocalBoard) -> Self {
        Self::local(board)
    }
}

#[cfg(feature = "local")]
impl Client {
    /// Open an isolated board without files, sockets or background tasks.
    pub fn memory() -> Self {
        Self::local(LocalBoard::memory())
    }

    /// Use the same trusted in-process principal as [`LocalBoard::post`].
    pub fn local(board: LocalBoard) -> Self {
        Self::local_as(board, "board:client", None)
    }

    /// Select an identity inside a trusted host. In-process calls are administrative.
    /// Use an authenticated HTTP connection for untrusted callers.
    pub fn local_as(board: LocalBoard, principal: &str, profile: Option<&str>) -> Self {
        Self(Transport::Local {
            board,
            identity: LocalIdentity {
                principal: principal.into(),
                profile: profile.map(str::to_owned),
            },
        })
    }

    /// Build a request for [`crate::Commands::execute`] with the same local
    /// principal, normalized profile and path as this client's ordinary calls.
    /// This does not perform any I/O. Never forward untrusted requests as-is.
    pub fn local_request(&self, method: &str, path: &str) -> Result<Request> {
        match &self.0 {
            Transport::Local { identity, .. } => identity.request(method, path),
            Transport::Http(_) => Err(BoardError::new(
                400,
                "not_local",
                "a board transaction requires a local client",
            )
            .into()),
        }
    }

    /// Open a persistent directory without binding a socket.
    ///
    /// Uses SQLx 0.9.1 SQLite with one connection per store, WAL,
    /// `synchronous=NORMAL`, a 5 second `busy_timeout` and `BEGIN IMMEDIATE`
    /// write transactions. Existing data directories open without migrations,
    /// and attachments are write-once.
    pub async fn sqlite(dir: impl AsRef<std::path::Path> + Send) -> Result<Self> {
        Ok(Self::local(LocalBoard::open_sqlite(dir).await?))
    }

    /// Connect to PostgreSQL from a Tokio runtime using the built-in store.
    ///
    /// Reuses the JSONB/BYTEA tables without migrations and does not enable
    /// SQLx TLS; use a local connection or an existing encrypted channel.
    #[cfg(feature = "postgres")]
    pub async fn postgres(url: impl Into<String>) -> Result<Self> {
        Ok(Self::local(LocalBoard::open_postgres(url).await?))
    }

    /// Borrow the embedded service, for instance to start its background worker.
    pub fn local_board(&self) -> Option<&LocalBoard> {
        match &self.0 {
            Transport::Local { board, .. } => Some(board),
            Transport::Http(_) => None,
        }
    }
}

impl Client {
    /// Follow events strictly after `after`. Save the last processed event's
    /// cursor to resume. Dropping the stream cancels the pending read.
    ///
    /// Uses the reconnecting HTTP event stream or waits on the in-process board.
    /// No reader task runs separately from the caller.
    pub fn subscribe(
        &self,
        after: impl Into<String>,
    ) -> impl futures_util::Stream<Item = Result<crate::Event>> + Send + 'static {
        use futures_util::StreamExt;
        let board = self.clone();
        let after = after.into();
        async_stream::try_stream! {
            match &board.0 {
                Transport::Http(http) => {
                    let events = http.subscribe(serde_json::json!({"after":after}));
                    futures_util::pin_mut!(events);
                    while let Some(row) = events.next().await {
                        let mut event = serde_json::from_value(row?)?;
                        crate::messages::normalize_event(&mut event);
                        yield event;
                    }
                }
                #[cfg(feature = "local")]
                Transport::Local { .. } => {
                    let mut cursor = after;
                    loop {
                        let page = board.events(&cursor, std::time::Duration::from_secs(15)).await?;
                        cursor = page.cursor;
                        for event in page.events {
                            yield event;
                        }
                    }
                }
            }
        }
    }
}
