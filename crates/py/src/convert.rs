use std::sync::Arc;

use pyo3::conversion::IntoPyObjectExt;
use pyo3::exceptions::{PyOverflowError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};

use fastnosql_core::{Interner, Obj, Value};
use serde_json::{Map, Value as Json};

/* ------------------------------ Python -> Rust --------------------------- */

/// Query IR: kept as plain JSON, it is small and transient.
pub fn from_py_json(obj: &Bound<'_, PyAny>) -> PyResult<Json> {
    if obj.is_none() {
        return Ok(Json::Null);
    }
    if obj.is_instance_of::<PyBool>() {
        return Ok(Json::Bool(obj.extract::<bool>()?));
    }
    if obj.is_instance_of::<PyInt>() {
        if let Ok(int) = obj.extract::<i64>() {
            return Ok(Json::from(int));
        }
        if let Ok(uint) = obj.extract::<u64>() {
            return Ok(Json::from(uint));
        }
        return Err(PyOverflowError::new_err(
            "integer outside the range representable in JSON",
        ));
    }
    if obj.is_instance_of::<PyFloat>() {
        let real = obj.extract::<f64>()?;
        return serde_json::Number::from_f64(real)
            .map(Json::Number)
            .ok_or_else(|| PyValueError::new_err("nan and infinity have no JSON representation"));
    }
    if obj.is_instance_of::<PyString>() {
        return Ok(Json::String(obj.extract::<String>()?));
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        let mut map = Map::new();
        for (key, value) in dict.iter() {
            let key = key
                .extract::<String>()
                .map_err(|_| PyTypeError::new_err("query keys must be strings"))?;
            map.insert(key, from_py_json(&value)?);
        }
        return Ok(Json::Object(map));
    }
    if obj.is_instance_of::<PyList>() || obj.is_instance_of::<PyTuple>() {
        let mut items = Vec::with_capacity(obj.len()?);
        for item in obj.try_iter()? {
            items.push(from_py_json(&item?)?);
        }
        return Ok(Json::Array(items));
    }
    Err(PyTypeError::new_err(format!(
        "cannot use a value of type {} in a query",
        obj.get_type()
    )))
}

/// Document or patch: converted into the compact representation, interning field
/// names against the database vocabulary.
pub fn from_py_value(obj: &Bound<'_, PyAny>, vocab: &mut Interner) -> PyResult<Value> {
    if obj.is_none() {
        return Ok(Value::Null);
    }
    if obj.is_instance_of::<PyBool>() {
        return Ok(Value::Bool(obj.extract::<bool>()?));
    }
    if obj.is_instance_of::<PyInt>() {
        if let Ok(int) = obj.extract::<i64>() {
            return Ok(Value::Int(int));
        }
        if let Ok(uint) = obj.extract::<u64>() {
            return Ok(Value::UInt(uint));
        }
        return Err(PyOverflowError::new_err(
            "integer outside the range representable in JSON",
        ));
    }
    if obj.is_instance_of::<PyFloat>() {
        let real = obj.extract::<f64>()?;
        if !real.is_finite() {
            return Err(PyValueError::new_err(
                "nan and infinity have no JSON representation",
            ));
        }
        return Ok(Value::Float(real));
    }
    if obj.is_instance_of::<PyString>() {
        return Ok(Value::Str(obj.extract::<String>()?.into_boxed_str()));
    }
    if let Ok(dict) = obj.cast::<PyDict>() {
        let mut pairs = Vec::with_capacity(dict.len());
        for (key, value) in dict.iter() {
            let name = key
                .extract::<String>()
                .map_err(|_| PyTypeError::new_err("document keys must be strings"))?;
            let name = vocab.intern(&name);
            pairs.push((name, from_py_value(&value, vocab)?));
        }
        return Ok(Value::Obj(Obj::from_pairs(pairs)));
    }
    if obj.is_instance_of::<PyList>() || obj.is_instance_of::<PyTuple>() {
        let mut items = Vec::with_capacity(obj.len()?);
        for item in obj.try_iter()? {
            items.push(from_py_value(&item?, vocab)?);
        }
        return Ok(Value::Array(items.into_boxed_slice()));
    }
    Err(PyTypeError::new_err(format!(
        "cannot store a value of type {}",
        obj.get_type()
    )))
}

pub fn from_py_document(obj: &Bound<'_, PyAny>, vocab: &mut Interner) -> PyResult<Value> {
    let value = from_py_value(obj, vocab)?;
    match value {
        Value::Obj(_) => Ok(value),
        _ => Err(PyTypeError::new_err(
            "documents must be JSON objects at the top level",
        )),
    }
}

pub fn from_py_patch(obj: &Bound<'_, PyAny>, vocab: &mut Interner) -> PyResult<Obj> {
    match from_py_value(obj, vocab)? {
        Value::Obj(patch) => Ok(patch),
        _ => Err(PyTypeError::new_err(
            "update expects a mapping of fields to new values",
        )),
    }
}

/* ------------------------------ Rust -> Python --------------------------- */

pub fn to_py(py: Python<'_>, value: &Value) -> PyResult<Py<PyAny>> {
    match value {
        Value::Null => Ok(py.None()),
        Value::Bool(flag) => flag.into_py_any(py),
        Value::Int(int) => int.into_py_any(py),
        Value::UInt(uint) => uint.into_py_any(py),
        Value::Float(real) => real.into_py_any(py),
        Value::Str(text) => text.as_ref().into_py_any(py),
        Value::Array(items) => {
            let list = PyList::empty(py);
            for item in items.iter() {
                list.append(to_py(py, item)?)?;
            }
            Ok(list.into_any().unbind())
        }
        Value::Obj(obj) => {
            let dict = PyDict::new(py);
            for (key, value) in obj.iter() {
                dict.set_item(key.as_ref(), to_py(py, value)?)?;
            }
            Ok(dict.into_any().unbind())
        }
    }
}

/// `[(doc_id, document), ...]`, keeping ids out of the document itself.
pub fn rows_to_py(py: Python<'_>, rows: Vec<(u64, Arc<Value>)>) -> PyResult<Py<PyAny>> {
    let list = PyList::empty(py);
    for (doc_id, doc) in rows {
        let document = to_py(py, doc.as_ref())?;
        list.append(PyTuple::new(py, [doc_id.into_py_any(py)?, document])?)?;
    }
    Ok(list.into_any().unbind())
}
