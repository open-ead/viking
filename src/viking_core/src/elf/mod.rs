//! ELF utils
//!
//! TODO - could use some help to populate the documentation

// // Extract information from parsed ELF
// mod extractors;

// /// ELF data types
// mod types;
// pub use types::*;
//
// /// Misc utils
// mod util;
// pub use util::*;

mod driver;
pub use driver::*;

// there are 3 places you could implement "getting" information from ELF:
// - implement in the loading/parsing phase in elf_parse.rs if it requires
//   precomputing more data structures
// - implement in elf_accessors.rs if it is a cheap algorithm on the existing
//   data structures
// - implement helper accessors directly on various structures.

// loading and parsing the ELF
mod elf_parse;
pub use elf_parse::*;
// accessors implementation on the loaded ELF
mod elf_accessors;
pub use elf_accessors::*;

/// Various data structures that holds data parsed from the ELF
mod elf_data;
pub use elf_data::*;

mod base_types;
pub use base_types::*;

// AI generated code dumpster
mod slop {
    mod symbol_relationship_graph;
    pub use symbol_relationship_graph::*;
    mod dwarf_build_unit_index;
    pub use dwarf_build_unit_index::*;
    mod dwarf_resolve_units;
    pub use dwarf_resolve_units::*;
}
