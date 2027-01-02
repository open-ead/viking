use colored::ColoredString;
use colored::Colorize;
use cu::pre::*;
use itertools::Itertools;
use rustc_hash::{FxHashMap, FxHashSet};

#[cfg(feature = "python")]
use crate::pyinterop;
use crate::pyinterop::pre::*;

/// Label for an address
///
/// Each `AddressLabel` is guaranteed to hold at least one name.
/// It may hold exactly one name that can be empty or non-empty,
/// but if it holds more than one name, then every name must be non-empty.
///
/// One example of a function having multiple names is when the compiler merges
/// the C1/C2 constructors or D1/D2 destructors
#[derive(Clone, Debug, PartialEq, Eq, Display, Hash, Into)]
#[display("{:?}", self.0)]
#[repr(transparent)]
pub struct AddressLabel(Vec<String>);
impl Default for AddressLabel {
    fn default() -> Self {
        Self(vec![Default::default()])
    }
}
impl AddressLabel {
    /// Create a new address label from a list of names, checking the invariants
    pub fn new(names: Vec<String>) -> cu::Result<Self> {
        match names.len() {
            0 => Ok(Default::default()),
            1 => Ok(Self::new_single(names.into_iter().next().unwrap())),
            _ => Self::new_many(names),
        }
    }
    /// Create a new address label from a list of names, without validation
    pub fn new_unchecked(name: Vec<String>) -> Self {
        Self(name)
    }
    /// Create a new address label with a single name
    pub fn new_single(name: impl Into<String>) -> Self {
        Self(vec![name.into()])
    }
    /// Create a new address label with many names
    pub fn new_many(name: impl IntoIterator<Item = impl Into<String>>) -> cu::Result<Self> {
        let name = name.into_iter().map(Into::into).collect_vec();
        if name.len() > 1 {
            for n in &name {
                if n.is_empty() {
                    cu::bail!("AddressLabel with more than one names cannot have empty names")
                }
            }
        }
        if name.is_empty() {
            cu::bail!("AddressLabel must have at least one name")
        }

        Ok(Self(name))
    }
    /// Get the name (first if it has multiple names)
    pub fn name(&self) -> &str {
        // unwrap: AddressLabel invariant
        self.0.first().unwrap()
    }

    /// Get all names
    pub fn names(&self) -> &[String] {
        &self.0
    }
}

#[allow(clippy::clone_on_copy)] // pyo3 didn't suppress warnings in there generated code
mod status_imp {
    use super::*;
    /// Decompilation status of a function/symbol
    #[derive(Default, Clone, Copy, Serialize, Deserialize, Debug, Display, PartialEq, Eq, Hash)]
    #[display("{}", self.description())]
    #[pyclass(from_py_object, str)]
    pub enum Status {
        /// Decompiled and matching
        Matching,
        /// Decompiled and not matching due to minor mismatches
        NonMatchingMinor,
        /// Decompiled and not matching due to major mismatches
        NonMatchingMajor,
        /// Unnamed or not decompiled
        #[default]
        NotDecompiled,
        /// Work in progress
        Wip,
        /// Library function - out of scope for decompilation
        Library,
    }
}
pub use status_imp::Status;
impl Status {
    /// Parse status string into enum
    pub fn from_name(s: &str) -> cu::Result<Self> {
        Ok(match s.trim() {
            "NonMatchingMinor" => Self::NonMatchingMinor,
            "NonMatchingMajor" => Self::NonMatchingMajor,
            "Matching" => Self::Matching,
            "NotDecompiled" => Self::NotDecompiled,
            "Wip" => Self::Wip,
            "Library" => Self::Library,
            other => cu::bail!("invalid status string: {other}"),
        })
    }
    /// Parse status code into enum
    pub fn from_code(s: &str) -> cu::Result<Self> {
        let s = s.trim();
        let mut chars = s.chars();
        let Some(c) = chars.next() else {
            cu::bail!("invalid status code: {s}");
        };
        if chars.next().is_some() {
            cu::bail!("invalid status code: {s}");
        }
        Self::from_char(c)
    }
    /// Parse status code into enum
    ///
    /// See source code for the mapping
    pub fn from_char(c: char) -> cu::Result<Self> {
        Ok(match c {
            'm' => Self::NonMatchingMinor,
            'M' => Self::NonMatchingMajor,
            'O' => Self::Matching,
            'U' => Self::NotDecompiled,
            'W' => Self::Wip,
            'L' => Self::Library,
            other => cu::bail!("invalid status code: {other}"),
        })
    }
    /// Parse a string into a set.
    ///
    /// The string can be:
    /// - A status name (e.g. `NotDecompiled`),
    /// - A list of status char codes (e.g. `OUMmL`). Non-alphanumeric characters are ignored.
    /// - Case-insensitive `all` that is parsed to all values or `none` that is parsed to no values
    pub fn parse_set(s: &str) -> cu::Result<FxHashSet<Self>> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("all") {
            return Ok(Self::all().iter().copied().collect());
        }
        if s.eq_ignore_ascii_case("none") {
            return Ok(Default::default());
        }
        if let Ok(x) = Self::from_name(s) {
            return Ok(std::iter::once(x).collect());
        }
        let mut set = FxHashSet::default();
        for c in s.chars() {
            if !c.is_alphanumeric() {
                continue;
            }
            let x = Self::from_char(c)?;
            set.insert(x);
        }
        Ok(set)
    }

    /// Get a list of all statuses.
    pub fn all() -> &'static [Self] {
        &[
            Self::Matching,
            Self::NonMatchingMajor,
            Self::NonMatchingMinor,
            Self::NotDecompiled,
            Self::Wip,
            Self::Library,
        ]
    }

    /// Get the single-character code representation
    pub fn code(self) -> char {
        match self {
            Self::Matching => 'O',
            Self::NonMatchingMinor => 'm',
            Self::NonMatchingMajor => 'M',
            Self::NotDecompiled => 'U',
            Self::Wip => 'W',
            Self::Library => 'L',
        }
    }
    /// Get descriptive string
    pub fn description(self) -> &'static str {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/functions.rs#L21
        match self {
            Self::Matching => "matching",
            Self::NonMatchingMinor => "non-matching (minor)",
            Self::NonMatchingMajor => "non-matching (major)",
            Self::NotDecompiled => "not decompiled",
            Self::Wip => "WIP",
            Self::Library => "library function",
        }
    }

    /// Get descriptive string with color code
    pub fn colored_description(self) -> ColoredString {
        self.color(self.description())
    }

    /// Color-code some text with the style of this status
    pub fn color(self, text: &str) -> ColoredString {
        match self {
            Status::Matching => text.green().bold(),
            Status::NonMatchingMinor => text.green(),
            Status::NonMatchingMajor => text.yellow(),
            Status::NotDecompiled => text.yellow().dimmed(),
            Status::Wip => text.cyan(),
            Status::Library => text.dimmed(),
        }
    }
}
/// A map of [`Status`] to type `T` that supports serialization with a consistent order.
#[derive(Default, Clone, Debug, Deserialize, PartialEq, Deref, DerefMut, From, Into)]
#[repr(transparent)]
// see serde_impl.rs for serialization - the map is always serialized according
// to the Status::all() order.
pub struct StatusMap<T>(FxHashMap<Status, T>);

#[rustfmt::skip]
#[cfg(feature = "python")]
#[pymethods]
impl Status {
    /// Parse status string into enum
    #[pyo3(name = "from_name")]
    #[staticmethod]
    fn py_from_name(s: &str) -> PyResult<Self> { pyinterop::into_pyresult(Self::from_name(s)) }
    /// Parse status code into enum
    #[pyo3(name = "from_code")]
    #[staticmethod]
    fn py_from_code(s: &str) -> PyResult<Self> { pyinterop::into_pyresult(Self::from_code(s)) }
    /// Parse a string into a set.
    ///
    /// The string can be:
    /// - A status name (e.g. `NotDecompiled`),
    /// - A list of status char codes (e.g. `OUMmL`). Non-alphanumeric characters are ignored.
    /// - Case-insensitive `all` that is parsed to all values or `none` that is parsed to no values
    #[pyo3(name = "parse_set")]
    #[staticmethod]
    fn py_parse_set(s: &str) -> PyResult<FxHashSet<Self>> { pyinterop::into_pyresult(Self::parse_set(s)) }
    /// Get a list of all statuses
    #[pyo3(name = "all")]
    #[staticmethod]
    fn py_all() -> Vec<Self> { Self::all().to_vec() }
    /// Get the single-character code representation
    #[pyo3(name = "code")]
    fn py_code(&self) -> char { self.code() }
    /// Get descriptive string
    #[pyo3(name = "description")]
    fn py_description(&self) -> &'static str { self.description() }
}
