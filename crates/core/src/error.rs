use std::fmt;
use std::io;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Json(serde_json::Error),
    /// On-disk record failed validation (CRC or structure).
    Corrupt(String),
    /// Another handle (usually another process) holds the database lock.
    Locked(String),
    BadQuery(String),
    /// Documents must be JSON objects at the top level.
    BadDoc(String),
    NoTable(String),
    TableExists(String),
    /// Configured document ceiling reached; refusing the write keeps the process
    /// alive instead of letting the OS kill it later.
    Capacity(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "io error: {e}"),
            Error::Json(e) => write!(f, "json error: {e}"),
            Error::Corrupt(m) => write!(f, "corrupt log: {m}"),
            Error::Locked(m) => write!(f, "database is locked: {m}"),
            Error::BadQuery(m) => write!(f, "invalid query: {m}"),
            Error::BadDoc(m) => write!(f, "invalid document: {m}"),
            Error::NoTable(m) => write!(f, "no such table: {m}"),
            Error::TableExists(m) => write!(f, "table already exists: {m}"),
            Error::Capacity(m) => write!(f, "capacity exceeded: {m}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            Error::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}
