use std::path::Path;

use csv::ReaderBuilder as CsvReaderBuilder;
use cu::pre::*;
use rustc_hash::FxHashMap;

use crate::config::Config;
use crate::elf;
use crate::fl;
use crate::pyinterop::pre::*;
#[cfg(feature = "python")]
use crate::python;
use crate::ui;

/// Load the data symbols CSVs from the specified paths
///
/// The data symbols CSVs should not have a header
#[cu::context("failed to load data symbols")]
pub fn load_data_symbols_at(
    config: &Config,
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
) -> cu::Result<DataSymbolMap> {
    let mut symbols = vec![];
    for path in paths {
        do_load_data_symbols_at_path(config, path.as_ref(), &mut symbols)?;
    }
    symbols.sort_by_key(|sym| sym.offset);
    let map = DataSymbolMap { symbols };
    map.validate()?;
    Ok(map)
}

#[inline(never)]
fn do_load_data_symbols_at_path(
    config: &Config,
    path: &Path,
    symbols: &mut Vec<DataSymbol>,
) -> cu::Result<()> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/checks.rs#L34
    let address_base = config.repo.address_base;
    let mut reader = cu::check!(
        CsvReaderBuilder::new()
            .has_headers(false)
            .quoting(false)
            .from_path(path),
        "fail to load data symbol csv file: '{}'",
        path.display()
    )?;
    let mut has_size_column = false;
    for (line, maybe_record) in reader.records().enumerate() {
        let record = &maybe_record?;
        if line == 0 {
            match record.len() {
                2 => {
                    // skip header
                    if record[0].to_lowercase() == "address" && record[1].to_lowercase() == "name" {
                        continue;
                    }
                }
                3 => {
                    has_size_column = true;
                    if record[0].to_lowercase() == "address"
                        && record[1].to_lowercase() == "size"
                        && record[2].to_lowercase() == "name"
                    {
                        continue;
                    }
                }
                x => {
                    cu::bail!(
                        "invalid number of fields in {}, line {}, expected 2 or 3 fields, got {x}",
                        path.display(),
                        line + 1
                    );
                }
            }
        }

        let expected_num_columns = if has_size_column { 3 } else { 2 };
        if expected_num_columns != record.len() {
            cu::bail!(
                "invalid number of fields in {}, line {}, expected 2 or 3 fields, got {}",
                path.display(),
                line + 1,
                record.len()
            );
        }

        let symbol = if has_size_column {
            DataSymbol {
                offset: fl::parse_abs_address_as_offset(config, &record[0])?,
                address_base,
                name: record[2].to_string(),
                size: cu::parse::<u32>(&record[1])?,
            }
        } else {
            DataSymbol {
                offset: fl::parse_abs_address_as_offset(config, &record[0])?,
                address_base,
                name: record[1].to_string(),
                size: 0,
            }
        };

        symbols.push(symbol);
    }
    Ok(())
}

/// Data symbols loaded from data symbol CSVs
///
/// ## Format
///
/// Each data symbol file should be a CSV with 2 or 3 columns, CSV header row is optional:
/// - Address and Name (in this order), or
/// - Address, Size, and Name (in this order)
///
/// If a header row exists, it must be in this order.
///
/// ## Symbol Sizes
///
/// When the file doesn't provide a Size column, the sizes will be loaded as 0.
/// The ELF [`hydrate_data_symbols`](crate::elf::SymbolTableByName::hydrate_data_symbols)
/// function lets you fill the size field with data from the decomp ELF. Decomp ELF
/// is needed since the original ELF does not provide this information.
///
/// Alternatively, if you'd like the size field to be loaded from the data symbol CSV
/// directly, you can use [this Python example script](https://github.com/open-ead/viking/pull/22#issuecomment-7876370327)
/// to convert a 2-column data symbol CSV to a 3-column one.
///
#[doc = "```ignore"] // pdoc doesn't properly handle the no_run/no_compile tags
/// use viking::{config, fl, elf};
///
/// let version = None; // use versionless files
/// let config = config::load_config()?;
/// let data_symbols = fl::load_data_symbols(&config, version)?;
/// let decomp_elf = elf::load_decomp_elf(&config, version)?;
/// let decomp_symtab = decomp_elf.make_symbol_map_by_name()?;
/// let data_symbols = decomp_symtab.hydrate_data_symbols(&data_symbols);
/// ```
///
#[derive(Default, Debug, Clone, PartialEq, Eq, Hash)]
#[pyclass(from_py_object)]
pub struct DataSymbolMap {
    /// Symbols. Must be sorted by address and do not overlap
    symbols: Vec<DataSymbol>,
}

impl DataSymbolMap {
    /// Create an empty data symbol map
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a data symbol map. The input `symbols` must be sorted by address
    /// and do not overlap
    pub fn new_unchecked(symbols: Vec<DataSymbol>) -> Self {
        Self { symbols }
    }

    /// Borrow the underlying slice
    pub fn as_slice(&self) -> &[DataSymbol] {
        &self.symbols
    }

    /// Check that symbol names are unique and that symbols don't overlap.
    ///
    /// The input must be sorted by address. Symbols with size 0 (i.e. unknown size)
    /// are skipped in the overlap check.
    fn validate(&self) -> cu::Result<()> {
        let mut seen = FxHashMap::with_capacity_and_hasher(self.symbols.len(), Default::default());
        // The last symbol with a known size. Since everything before it was checked
        // to not overlap, it's also the one with the greatest end address.
        let mut previous: Option<&DataSymbol> = None;

        for symbol in &self.symbols {
            if let Some(other) = seen.insert(symbol.name.as_str(), symbol) {
                // Not a hard failure, since there could be data symbols with internal
                // linkage. Print a warning in case it's a real error in the csv.
                ui::warn!(
                    "duplicate data symbol name '{}', at {:#x} and {:#x}",
                    symbol.name,
                    other.get_start(),
                    symbol.get_start()
                );
            }

            if symbol.size == 0 {
                continue;
            }
            if let Some(previous) = previous
                && symbol.get_start() < previous.get_end()
            {
                cu::bail!(
                    "data symbols overlap: '{}' ({:#x}..{:#x}) and '{}' ({:#x}..{:#x})",
                    previous.name,
                    previous.get_start(),
                    previous.get_end(),
                    symbol.name,
                    symbol.get_start(),
                    symbol.get_end()
                );
            }
            previous = Some(symbol);
        }

        Ok(())
    }

    /// Populate size field according to the symbol data in the ELF.
    /// Note that sizes are not checked against current values.
    pub fn hydrate_sizes<E: elf::StableDeref>(&mut self, elf: &elf::ElfInfo<E>) {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/checks.rs#L34
        for sym in &mut self.symbols {
            let z = elf.get_symbols_by_name(&sym.name);
            if z.len() > 1 {
                ui::warn!(
                    "found more than one data symbol with name {} in the decomp elf, likely because they are in different TUs. TODO - future file list format will track data symbols by TU",
                    ui::SymbolNameFormat::new(&sym.name)
                );
                continue;
            }
            let Some(z) = z.first() else {
                continue;
            };
            assert!(z.st_size <= u32::MAX as u64);
            sym.size = z.st_size as u32;
        }
    }

    /// Search for a data symbol whose address range contains `offset`.
    /// `offset` should be the offset within the original executable (address
    /// without the address_base).
    ///
    /// Return the data symbol and the offset within the data symbol if found.
    ///
    /// If the data symbol has size 0, it will still be returned if `offset` matches
    /// its address exactly.
    pub fn get_by_offset(&self, offset: u32) -> Option<(&DataSymbol, u32)> {
        let orig_addr = self.symbols.first()?.address_base + offset as u64;
        self.get_by_orig_addr(orig_addr)
    }

    /// Search for a data symbol whose address range contains `orig_addr`.
    /// `orig_addr` should have the address base as configured in the config.
    ///
    /// Return the data symbol and the offset within the data symbol if found.
    ///
    /// If the data symbol has size 0, it will still be returned if `orig_addr` matches
    /// its address exactly.
    pub fn get_by_orig_addr(&self, orig_addr: u64) -> Option<(&DataSymbol, u32)> {
        // since symbols are sorted and don't overlap, only the last symbol
        // that starts at or before orig_addr can contain it
        let end = self
            .symbols
            .partition_point(|symbol| symbol.get_start() <= orig_addr);
        let symbol = self.symbols[..end].last()?;

        let offset = orig_addr - symbol.get_start();
        // offset 0 always matches, including when the symbol has size 0
        if offset == 0 || offset < symbol.size as u64 {
            Some((symbol, offset as u32))
        } else {
            None
        }
    }
}

#[rustfmt::skip]
#[cfg(feature = "python")]
#[pymethods]
impl DataSymbolMap {
    /// Clone the underlying `Vec` to Python as a `list`. Modifying the returned list
    /// will have no effect on the original map.
    pub fn clone_list(&self) -> Vec<DataSymbol> {
        self.symbols.clone()
    }

    /// Search for a data symbol whose address range contains `offset`.
    /// `offset` should be the offset within the original executable (address
    /// without the address_base).
    ///
    /// Return the data symbol and the offset within the data symbol if found.
    /// The returned offset is meaningless if the first value is `None`.
    ///
    /// If the data symbol has size 0, it will still be returned if `offset` matches
    /// its address exactly.
    ///
    /// The returned data symbol object is a clone of the data in the list. Modifying
    /// it will have no effect on the original map.
    #[pyo3(name = "get_by_offset")]
    pub fn py_get_by_offset(&self, offset: u32) -> (Option<DataSymbol>, u32) {
        match self.get_by_offset(offset) {
            Some((sym, off)) => (Some(sym.clone()), off),
            None => (None, 0)
        }
    }

    /// Search for a data symbol whose address range contains `orig_addr`.
    /// `orig_addr` should have the address base as configured in the config.
    ///
    /// Return the data symbol and the offset within the data symbol if found.
    /// The returned offset is meaningless if the first value is `None`.
    ///
    /// If the data symbol has size 0, it will still be returned if `orig_addr` matches
    /// its address exactly.
    ///
    /// The returned data symbol object is a clone of the data in the list. Modifying
    /// it will have no effect on the original map.
    #[pyo3(name = "get_by_orig_addr")]
    pub fn py_get_by_orig_addr(&self, orig_addr: u64) -> (Option<DataSymbol>, u32) {
        match self.get_by_orig_addr(orig_addr) {
            Some((sym, off)) => (Some(sym.clone()), off),
            None => (None, 0)
        }
    }
}

/// A data symbol entry in [`DataSymbolMap`]
#[derive(Default, Deserialize, Debug, Clone, PartialEq, Eq, Hash)]
#[pyclass(from_py_object)]
pub struct DataSymbol {
    /// Address of the symbol in the original executable, as offset
    /// from the base address defined in the config
    #[pyo3(get, set)]
    pub offset: u32,
    /// The base address, loaded from config
    #[serde(skip)]
    pub address_base: u64,
    /// Name of the symbol in our source code.
    #[pyo3(get, set)]
    pub name: String,
    /// Size of the symbol in our source code (according to ELF info).
    ///
    /// This is `0` unless hydrated by calling `hydrate_data_symbols`
    /// with a `SymbolTableByName`
    #[pyo3(get, set)]
    pub size: u32,
}

impl DataSymbol {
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
impl DataSymbol {
    /// Create a new empty `DataSymbol` with the given name, offset and size
    #[new]
    fn py_new(state: &python::State, name: String, offset: u32, size: u32) -> Self {
        Self {
            offset,
            address_base: state.config.repo.address_base,
            name,
            size
        }
    }
    /// The (absolute) start address in the original ELF
    #[getter(start)] fn py_get_start(&self) -> u64 { self.get_start() }
    /// The (absolute) end address in the original ELF
    #[getter(end)] fn py_get_end(&self) -> u64 { self.get_end() }
}
