use std::sync::Arc;

use pyo3::prelude::*;
use pyo3::types::PyDict;

use fastnosql_core::{Database, StorageMode, SyncMode, UpdateTarget};

use crate::convert::{from_py_document, from_py_json, from_py_patch, rows_to_py, to_py};
use crate::errors::PyErrExt;

#[pyclass(module = "fastnosql._fastnosql", name = "Database")]
pub struct PyDatabase {
    inner: Arc<Database>,
}

#[pymethods]
impl PyDatabase {
    #[new]
    #[pyo3(signature = (path, sync = "batch", max_docs = None, mode = "memory"))]
    fn new(path: &str, sync: &str, max_docs: Option<usize>, mode: &str) -> PyResult<Self> {
        let sync_mode = SyncMode::parse(sync).pye()?;
        let storage = StorageMode::parse(mode).pye()?;
        Ok(Self {
            inner: Arc::new(Database::open_mode(path, sync_mode, max_docs, storage).pye()?),
        })
    }

    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    #[getter]
    fn max_docs(&self) -> Option<usize> {
        self.inner.max_docs()
    }

    fn table(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyTable>> {
        let db = self.inner.clone();
        let table_name = name.to_string();
        let to_create = table_name.clone();
        py.detach(move || db.create_table(&to_create)).pye()?;
        Py::new(
            py,
            PyTable {
                db: self.inner.clone(),
                name: table_name,
            },
        )
    }

    fn tables(&self) -> Vec<String> {
        self.inner.table_names()
    }

    fn drop_table(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        let db = self.inner.clone();
        let table_name = name.to_string();
        py.detach(move || db.drop_table(&table_name)).pye()
    }

    fn flush(&self, py: Python<'_>) -> PyResult<()> {
        let db = self.inner.clone();
        py.detach(move || db.flush()).pye()
    }

    fn compact(&self, py: Python<'_>) -> PyResult<()> {
        let db = self.inner.clone();
        py.detach(move || db.compact()).pye()
    }

    fn stats(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let stats = self.inner.stats();
        let dict = PyDict::new(py);
        dict.set_item("tables", stats.tables)?;
        dict.set_item("documents", stats.documents)?;
        dict.set_item("log_bytes", stats.log_bytes)?;
        dict.set_item(
            "sync",
            match stats.sync {
                SyncMode::Always => "always",
                SyncMode::Batch => "batch",
                SyncMode::Off => "off",
            },
        )?;
        Ok(dict.into_any().unbind())
    }

    #[getter]
    fn path(&self) -> String {
        self.inner.path().display().to_string()
    }
}

#[pyclass(module = "fastnosql._fastnosql", name = "Table")]
pub struct PyTable {
    db: Arc<Database>,
    name: String,
}

#[pymethods]
impl PyTable {
    #[getter]
    fn name(&self) -> String {
        self.name.clone()
    }

    fn insert(&self, py: Python<'_>, doc: &Bound<'_, PyAny>) -> PyResult<u64> {
        let db = self.db.clone();
        let name = self.name.clone();
        // Interning happens with the GIL held but without the state lock, so the
        // two locks are never nested.
        let document = {
            let mut vocab = db.interner().write().unwrap_or_else(|e| e.into_inner());
            from_py_document(doc, &mut vocab)?
        };
        py.detach(move || db.insert(&name, document)).pye()
    }

    fn insert_multiple(&self, py: Python<'_>, docs: &Bound<'_, PyAny>) -> PyResult<Vec<u64>> {
        let db = self.db.clone();
        let name = self.name.clone();
        let mut converted = Vec::with_capacity(docs.len()?);
        {
            let mut vocab = db.interner().write().unwrap_or_else(|e| e.into_inner());
            for item in docs.try_iter()? {
                converted.push(from_py_document(&item?, &mut vocab)?);
            }
        }
        py.detach(move || db.insert_many(&name, converted)).pye()
    }

    fn get(&self, py: Python<'_>, doc_id: u64) -> PyResult<Option<Py<PyAny>>> {
        let db = self.db.clone();
        let name = self.name.clone();
        let found = py.detach(move || db.get(&name, doc_id)).pye()?;
        match found {
            Some(doc) => Ok(Some(to_py(py, doc.as_ref())?)),
            None => Ok(None),
        }
    }

    fn all(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let db = self.db.clone();
        let name = self.name.clone();
        let rows = py.detach(move || db.all(&name)).pye()?;
        rows_to_py(py, rows)
    }

    fn search(&self, py: Python<'_>, query: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let query = from_py_json(query)?;
        let db = self.db.clone();
        let name = self.name.clone();
        let rows = py.detach(move || db.search(&name, &query)).pye()?;
        rows_to_py(py, rows)
    }

    fn search_ids(&self, py: Python<'_>, query: &Bound<'_, PyAny>) -> PyResult<Vec<u64>> {
        let query = from_py_json(query)?;
        let db = self.db.clone();
        let name = self.name.clone();
        py.detach(move || db.search_ids(&name, &query)).pye()
    }

    fn all_ids(&self, py: Python<'_>) -> PyResult<Vec<u64>> {
        let db = self.db.clone();
        let name = self.name.clone();
        py.detach(move || db.all_ids(&name)).pye()
    }

    fn get_many(&self, py: Python<'_>, ids: Vec<u64>) -> PyResult<Vec<(u64, Py<PyAny>)>> {
        let db = self.db.clone();
        let name = self.name.clone();
        let rows = py.detach(move || db.get_many(&name, &ids)).pye()?;
        let mut out = Vec::with_capacity(rows.len());
        for (doc_id, doc) in rows {
            out.push((doc_id, to_py(py, doc.as_ref())?));
        }
        Ok(out)
    }

    fn search_json(&self, py: Python<'_>, query: &Bound<'_, PyAny>) -> PyResult<String> {
        let query = from_py_json(query)?;
        let db = self.db.clone();
        let name = self.name.clone();
        py.detach(move || db.search_json(&name, &query)).pye()
    }

    fn count(&self, py: Python<'_>) -> PyResult<usize> {
        let db = self.db.clone();
        let name = self.name.clone();
        py.detach(move || db.count(&name)).pye()
    }

    #[pyo3(signature = (patch, query=None, doc_ids=None))]
    fn update(
        &self,
        py: Python<'_>,
        patch: &Bound<'_, PyAny>,
        query: Option<&Bound<'_, PyAny>>,
        doc_ids: Option<Vec<u64>>,
    ) -> PyResult<usize> {
        let db = self.db.clone();
        let name = self.name.clone();
        let fields = {
            let mut vocab = db.interner().write().unwrap_or_else(|e| e.into_inner());
            from_py_patch(patch, &mut vocab)?
        };
        let target = build_target(query, doc_ids)?;
        py.detach(move || db.update(&name, &fields, &target)).pye()
    }

    fn upsert(
        &self,
        py: Python<'_>,
        doc: &Bound<'_, PyAny>,
        query: &Bound<'_, PyAny>,
    ) -> PyResult<(u64, bool)> {
        let db = self.db.clone();
        let name = self.name.clone();
        let document = {
            let mut vocab = db.interner().write().unwrap_or_else(|e| e.into_inner());
            from_py_document(doc, &mut vocab)?
        };
        let condition = from_py_json(query)?;
        py.detach(move || db.upsert(&name, &document, &condition))
            .pye()
    }

    #[pyo3(signature = (query=None, doc_ids=None))]
    fn remove(
        &self,
        py: Python<'_>,
        query: Option<&Bound<'_, PyAny>>,
        doc_ids: Option<Vec<u64>>,
    ) -> PyResult<Vec<u64>> {
        let target = build_target(query, doc_ids)?;
        let db = self.db.clone();
        let name = self.name.clone();
        py.detach(move || db.remove(&name, &target)).pye()
    }

    fn truncate(&self, py: Python<'_>) -> PyResult<()> {
        let db = self.db.clone();
        let name = self.name.clone();
        py.detach(move || db.truncate(&name)).pye()
    }

    fn create_index(&self, py: Python<'_>, path: &str) -> PyResult<()> {
        let db = self.db.clone();
        let name = self.name.clone();
        let path = path.to_string();
        py.detach(move || db.create_index(&name, &path)).pye()
    }

    fn drop_index(&self, py: Python<'_>, path: &str) -> PyResult<()> {
        let db = self.db.clone();
        let name = self.name.clone();
        let path = path.to_string();
        py.detach(move || db.drop_index(&name, &path)).pye()
    }

    fn indexes(&self, py: Python<'_>) -> PyResult<Vec<String>> {
        let db = self.db.clone();
        let name = self.name.clone();
        py.detach(move || db.index_names(&name)).pye()
    }

    fn info(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let db = self.db.clone();
        let name = self.name.clone();
        let info = py.detach(move || db.table_info(&name)).pye()?;
        let dict = PyDict::new(py);
        dict.set_item("name", info.name)?;
        dict.set_item("documents", info.documents)?;
        dict.set_item("next_id", info.next_id)?;
        dict.set_item("indexes", info.indexes)?;
        Ok(dict.into_any().unbind())
    }
}

fn build_target(
    query: Option<&Bound<'_, PyAny>>,
    doc_ids: Option<Vec<u64>>,
) -> PyResult<UpdateTarget> {
    if let Some(ids) = doc_ids {
        return Ok(UpdateTarget::Ids(ids));
    }
    match query {
        Some(condition) => Ok(UpdateTarget::Query(from_py_json(condition)?)),
        None => Ok(UpdateTarget::All),
    }
}
