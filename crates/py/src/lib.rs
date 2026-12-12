mod convert;
mod errors;
mod pytypes;

use pyo3::prelude::*;

#[pymodule]
fn _fastnosql(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<pytypes::PyDatabase>()?;
    module.add_class::<pytypes::PyTable>()?;
    module.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
