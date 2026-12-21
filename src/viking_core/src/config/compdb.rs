use std::path::Path;
#[cfg(feature = "python")]
use std::path::PathBuf;

use cu::pre::*;

use crate::config::{Config, slop};
use crate::pyinterop::pre::*;

/// Represents an entry of the compilation database.
#[derive(DebugCustom, Display, Clone, PartialEq, Eq, Deref, DerefMut, Into, From)]
#[repr(transparent)]
#[debug("{:#?}", self.0)]
#[display("{:#?}", self.0)]
#[pyclass(from_py_object, str, module = "viking._core")]
pub struct CompDbEntry(json_compilation_db::Entry);

impl CompDbEntry {
    /// Convert into the raw inner type which allows direct owned field access
    #[inline(always)]
    pub fn into_raw(self) -> json_compilation_db::Entry {
        self.into()
    }
}

#[rustfmt::skip]
#[cfg(feature = "python")]
#[pymethods]
impl CompDbEntry {
    /// The main translation unit source processed by this compilation step
    #[getter(file)] fn py_file(&self) -> PathBuf { self.file.clone() }
    #[setter(file)] fn py_set_file(&mut self, file: PathBuf) { self.file = file }
    /// The compile command executed, as a list of arguments
    #[getter(arguments)] fn py_arguments(&self) -> Vec<String> { self.arguments.clone() }
    #[setter(arguments)] fn py_set_arguments(&mut self, arguments: Vec<String>) { self.arguments = arguments }
    /// The working directory of the compilation
    #[getter(directory)] fn py_directory(&self) -> PathBuf { self.directory.clone() }
    #[setter(directory)] fn py_set_directory(&mut self, directory: PathBuf) { self.directory = directory }
    /// The name of the output created by this compilation step, if any
    #[getter(output)] fn py_output(&self) -> Option<PathBuf> { self.output.clone() }
    #[setter(output)] fn py_set_output(&mut self, output: Option<PathBuf>) { self.output = output }
}
/// Efficiently load a single entry from the compilation database, using the file
/// as the key.
#[inline(always)]
pub fn load_compilation_database_entry(
    config: &Config,
    source_file: impl AsRef<str>,
    version: Option<&str>,
) -> cu::Result<CompDbEntry> {
    load_compilation_database_entry_at_imp(
        &config.repo.compilation_database_with_version(version),
        source_file.as_ref(),
    )
}

/// Efficently load a single entry from the compilation database from the given path, using the file
/// as the key.
#[inline(always)]
pub fn load_compilation_database_entry_at(
    path: impl AsRef<Path>,
    source_file: impl AsRef<str>,
) -> cu::Result<CompDbEntry> {
    load_compilation_database_entry_at_imp(path.as_ref(), source_file.as_ref())
}

#[cu::context("failed to load compilation database for source file '{source_file}'")]
fn load_compilation_database_entry_at_imp(
    path: &Path,
    source_file: &str,
) -> cu::Result<CompDbEntry> {
    // Read the whole file at once and parse the JSON manually.
    // json_compilation_db::from_file is terribly slow.
    let data_str = if path.is_dir() {
        cu::fs::read_string(path.join("compile_commands.json"))?
    } else {
        cu::fs::read_string(path)?
    };
    slop::load_compdb_fast(&data_str, source_file).map(Into::into)
}
