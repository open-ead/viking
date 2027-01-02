use std::ops::Deref;
use std::sync::Arc;

use cu::pre::*;
use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::demangle;
use crate::elf;
use crate::fl;
#[cfg(feature = "python")]
use crate::pyinterop;
use crate::pyinterop::pre::*;
#[cfg(feature = "python")]
use crate::python;

pub type InfoAddrMap = FxHashMap<u32, fl::Info>;

/// List of all [`Info`]s
#[derive(Clone, Default, Constructor, Into, Debug, Deref, DerefMut, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct InfoList(Vec<Info>);
impl InfoList {
    /// Create a new filtered function list with only symbols from the ELF
    pub fn filter_by_elf_syms<E: elf::StableDeref>(&self, elf: &elf::ElfInfo<E>) -> Self {
        self.filter(|f| {
            f.names()
                .iter()
                .any(|name| elf.sym_names().contains_name(name))
        })
    }
    /// Create a new filtered function list
    pub fn filter<P: FnMut(&Info) -> bool>(&self, mut predicate: P) -> Self {
        Self(
            self.0
                .iter()
                .filter(|info| predicate(info))
                .cloned()
                .collect(),
        )
    }
    /// Create a map of name (label) to [`Info`]
    pub fn make_known_function_name_map(&self) -> FxHashMap<&str, fl::Info> {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/functions.rs#L232
        let mut known_functions =
            FxHashMap::with_capacity_and_hasher(self.len(), Default::default());

        for function in self.iter() {
            for label in function.label.names() {
                known_functions.insert(label.as_str(), function.clone());
            }
        }

        known_functions
    }
    /// Find in the list of symbols whose name matches the input exactly
    pub fn find_exact(&self, name: &str) -> Self {
        let mut candidates = self
            .0
            .par_iter()
            .filter(|info| info.names().iter().any(|x| x == name))
            .cloned()
            .collect::<Vec<_>>();
        candidates.sort_by_key(|info| info.offset);
        Self(candidates)
    }

    /// Fuzzy search symbol info given the query string. Return matched symbol infos.
    ///
    /// If `prefer_exact` is true, it will return just the exact match if there is any.
    pub fn find_fuzzy(&self, name: &str, prefer_exact: bool) -> Self {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/functions.rs#L257
        if prefer_exact {
            let exact_matches = self.find_exact(name);
            if !exact_matches.is_empty() {
                return exact_matches;
            }
        }
        // Find all functions whose demangled name contains the specified string.
        // This is more expensive than a simple string comparison, so only do this after
        // we have failed to find an exact match.
        let mut candidates = self
            .0
            .par_iter()
            .filter(|function| demangle::raw_or_demangled_contains(function.name(), name))
            .cloned()
            .collect::<Vec<_>>();

        candidates.sort_by_key(|info| info.offset);
        Self(candidates)
    }
}

#[cfg_attr(
    not(feature = "python"),
    doc = "Clone-on-write handle to an [`InfoData`]"
)]
#[cfg_attr(
    feature = "python",
    doc = "Clone-on-write handle to the underlying function info (on the Rust side)"
)]
#[derive(Default, Deserialize, Clone, Debug, Display, PartialEq, Eq, Hash)]
#[display("{:#?}", self.0)]
#[pyclass(from_py_object, str)]
#[serde(transparent)]
pub struct Info(Arc<InfoData>);
impl Deref for Info {
    type Target = InfoData;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl From<InfoData> for Info {
    fn from(value: InfoData) -> Self {
        Self(Arc::new(value))
    }
}
impl Info {
    /// Update the info, cloning to a new copy if the underlying data
    /// is currently shared. AsMut/DerefMut is not implemented so
    /// caller is aware of the clone-on-write nature.
    pub fn data_mut(&mut self) -> &mut InfoData {
        Arc::make_mut(&mut self.0)
    }

    /// Clone a new copy of the underlying data
    pub fn clone_data(&self) -> InfoData {
        self.0.as_ref().clone()
    }
}

/// Information about an address
#[derive(Default, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct InfoData {
    /// The address as offset from the base address defined in the config
    pub offset: u32,
    /// The base address, loaded from config
    #[serde(skip)]
    pub address_base: u64,
    /// Size of the symbol at the address
    pub size: u32,
    /// Name(s) of the symbol at the address
    pub label: fl::AddressLabel,
    /// Decompilation status of the symbol
    pub status: fl::Status,
    /// If the symbol's placement into a TU is lazy. Typically marked with V or W
    /// in the output of llvm-nm.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lazy: bool,
    /// If the symbol name is a guess instead of from some string in the original binary
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guess: bool,
}
impl InfoData {
    pub fn new(
        address_base: u64,
        offset: u32,
        size: u32,
        label: fl::AddressLabel,
        status: fl::Status,
    ) -> Self {
        Self {
            offset,
            address_base,
            size,
            label,
            status,
            lazy: false,
            guess: false,
        }
    }
}

impl InfoData {
    /// Return `true` if the function is not a library function and
    /// has been worked on (i.e. is not `U`)
    #[inline(always)]
    pub fn is_decompiled(&self) -> bool {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/functions.rs#L42
        !matches!(self.status, fl::Status::NotDecompiled | fl::Status::Library)
    }
    /// Get the name (first if multiple)
    #[inline(always)]
    pub fn name(&self) -> &str {
        self.label.name()
    }
    /// Get all names
    #[inline(always)]
    pub fn names(&self) -> &[String] {
        self.label.names()
    }
    /// Get the (absolute) start address in the original ELF
    #[inline(always)]
    pub fn get_start(&self) -> u64 {
        self.address_base + self.offset as u64
    }
    /// Get the (absolute) end address in the original ELF
    #[inline(always)]
    pub fn get_end(&self) -> u64 {
        self.get_start() + self.size as u64
    }
}

#[rustfmt::skip]
#[cfg(feature = "python")]
#[pymethods]
impl Info {
    /// Create a new empty `Info` with the given names
    #[new]
    fn py_new(state: &python::State, names: Vec<String>) -> PyResult<Self> {
        let label = pyinterop::into_pyresult(fl::AddressLabel::new(names))?;
        let info = InfoData {
            label,
            address_base: state.config.repo.address_base,
            ..Default::default()
        };
        Ok(info.into())
    }

    /// The address as offset from the base address defined in the config
    #[getter(offset)] fn py_offset(&self) -> u32 { self.offset }
    #[setter(offset)] fn py_set_offset(&mut self, offset: u32) { self.data_mut().offset = offset }
    /// Size of the symbol at the address
    #[getter(size)] fn py_size(&self) -> u32 { self.size }
    #[setter(size)] fn py_set_size(&mut self, size: u32) { self.data_mut().size = size }
    /// Decompilation status of the symbol
    #[getter(status)] fn py_status(&self) -> fl::Status { self.status }
    #[setter(status)] fn py_set_status(&mut self, status: fl::Status) { self.data_mut().status = status }
    /// If the symbol's placement into a TU is lazy. Typically marked with V or W
    /// in the output of llvm-nm.
    #[getter(lazy)] fn py_lazy(&self) -> bool { self.lazy }
    #[setter(lazy)] fn py_set_lazy(&mut self, lazy: bool) { self.data_mut().lazy = lazy }
    /// If the symbol name is a guess instead of from some string in the original binary
    #[getter(guess)] fn py_guess(&self) -> bool { self.guess }
    #[setter(guess)] fn py_set_guess(&mut self, guess: bool) { self.data_mut().guess = guess }
    /// Return `true` if the function is not a library function and
    /// has been worked on (i.e. is not `U`)
    #[getter(is_decompiled)] fn py_is_decompiled(&self) -> bool { self.is_decompiled() }
    /// The (absolute) start address in the original ELF
    #[getter(start)] fn py_get_start(&self) -> u64 { self.get_start() }
    /// The (absolute) end address in the original ELF
    #[getter(end)] fn py_get_end(&self) -> u64 { self.get_end() }

    // -- label (name) bindings --

    /// The number of names
    #[getter(names_len)] fn py_names_len(&self) -> usize { self.names().len() }
    /// The name (first if multiple)
    #[getter(name)] fn py_name(&self) -> String { self.name().to_string() }
    /// All names
    #[getter(names)] fn py_names(&self) -> Vec<String> { self.names().to_vec() }

    /// Set the names. Raises exception if there are more than one name and any of the name is
    /// empty.
    #[pyo3(name = "set_names")]
    fn py_set_names(&mut self, names: Vec<String>) -> PyResult<()> {
        let label = pyinterop::into_pyresult(fl::AddressLabel::new(names))?;
        self.data_mut().label = label;
        Ok(())
    }
}
