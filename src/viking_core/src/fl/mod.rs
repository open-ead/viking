//! File List utils
//!
//! **See [Specification](https://github.com/MonsterDruide1/OdysseyDecomp/blob/master/Contributing.md#the-file-list-format)**
//!
//! Note the CSV format for function listing is deprecated and will be removed in the future. Do not use!
//! This is also why there is no `write_file_list` wrapper that detects the format (unlike load).
//!
//! Note that when converting CSV to YAML, a function that is both C1 and C2 (or both D1 and D2)
//! only gets the one name from the CSV. The other label is not filled in.

/// Exported APIs
mod driver;
pub use driver::*;

mod base_types;
pub use base_types::*;

/// Select or resolve, interactively if needed, function info from query strings
mod query;
pub use query::*;

/// Implementation for the YAML file list format
mod file_list_yml;
pub use file_list_yml::*;

/// Implementation for the legacy CSV file list format
mod func_list_csv;
pub use func_list_csv::*;

/// Implementation for the data symbol CSV format
mod data_symbol_csv;
pub use data_symbol_csv::*;

/// Shared info structures
mod info;
pub use info::*;

/// Misc utils
mod util;
pub use util::{parse_abs_address, parse_abs_address_as_offset, parse_offset};

/// file list serialization/deserialization implementation details
mod serde_impl;
use serde_impl::*;
