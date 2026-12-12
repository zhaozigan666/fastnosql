use pyo3::exceptions::{
    PyKeyError, PyMemoryError, PyOSError, PyRuntimeError, PyTypeError, PyValueError,
};
use pyo3::PyErr;

use fastnosql_core::Error;

pub fn to_pyerr(err: Error) -> PyErr {
    match err {
        Error::Io(e) => PyOSError::new_err(e.to_string()),
        Error::Json(e) => PyValueError::new_err(format!("value cannot be encoded as JSON: {e}")),
        Error::Corrupt(m) => PyRuntimeError::new_err(format!("storage corruption: {m}")),
        Error::Locked(m) => PyRuntimeError::new_err(format!("database is locked: {m}")),
        Error::BadQuery(m) => PyValueError::new_err(format!("invalid query: {m}")),
        Error::BadDoc(m) => PyTypeError::new_err(format!("invalid document: {m}")),
        Error::NoTable(m) => PyKeyError::new_err(format!("no such table: {m}")),
        Error::TableExists(m) => PyValueError::new_err(format!("table already exists: {m}")),
        Error::Capacity(m) => PyMemoryError::new_err(format!("capacity exceeded: {m}")),
    }
}

/// `?` does not auto-convert engine errors (orphan rules), so results are
/// bridged explicitly at every call site through this one trait.
pub trait PyErrExt<T> {
    fn pye(self) -> Result<T, PyErr>;
}

impl<T> PyErrExt<T> for Result<T, Error> {
    fn pye(self) -> Result<T, PyErr> {
        self.map_err(to_pyerr)
    }
}
