use std::path::Path;

use csv::ReaderBuilder as CsvReaderBuilder;
use cu::pre::*;
use rustc_hash::FxHashMap;

use crate::config::Config;
use crate::fl;
use crate::pyinterop::pre::*;

/// Load the data symbols CSVs from the specified paths
///
/// The data symbols CSVs should not have a header
#[cu::context("failed to load data symbols")]
pub fn load_data_symbols_at(
    config: &Config,
    paths: impl IntoIterator<Item = impl AsRef<Path>>,
) -> cu::Result<DataSymbolMap> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/checks.rs#L34
    let mut symbols = vec![];
    let address_base= config.repo.address_base;
    for path in paths {
        let path = path.as_ref();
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
                        if record[0].to_lowercase() == "address" && record[1]
                        .to_lowercase() == "name" {
                            continue;
                        }
                    }
                    3 => {
                        has_size_column = true;
                        if record[0].to_lowercase() == "address" && 
                        record[1].to_lowercase() == "size" &&
                        record[2]
                        .to_lowercase() == "name" {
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
                    offset: fl::parse_abs_address_as_offset(config, &record[0])? ,
                    address_base,
                    name: record[2].to_string(),
                    size: cu::parse::<u32>(&record[1])?,
                }
            } else {
                DataSymbol {
                    offset: fl::parse_abs_address_as_offset(config, &record[0])? ,
                    address_base,
                    name: record[1].to_string(),
                    size: 0,
                }
            };

            symbols.push(symbol);
        }
    }
    symbols.sort_by_key(|sym| sym.offset);
    let map = DataSymbolMap { symbols };
    // map.validate()?;
    Ok(map)
}


/// Known data symbols loaded from data symbol CSVs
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
            cu::bail!(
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

    /// If addr is part of a known data symbol, this function returns the corresponding symbol.
    pub fn get(&self, addr: u64) -> Option<&DataSymbol> {
        // // Perform a binary search since `symbols` is sorted.
        // let i = self.symbols.binary_search_by(|x| x.addr.cmp(&addr)).ok()?;
        // Some(&self.symbols[i])
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/checks.rs#L68

        // FIXME: replace with std binary_search

        let mut a: isize = 0;
        let mut b: isize = self.symbols.len() as isize - 1;
        while a <= b {
            let m = a + (b - a) / 2;

            let mid_symbol = &self.symbols[m as usize];
            let mid_addr_begin = mid_symbol.get_start();
            let mid_addr_end = mid_symbol.get_end();

            if mid_addr_begin <= addr && addr < mid_addr_end {
                return Some(mid_symbol);
            }
            if addr <= mid_addr_begin {
                b = m - 1;
            } else if addr >= mid_addr_end {
                a = m + 1;
            } else {
                break;
            }
        }
        None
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
//
// #[rustfmt::skip]
// #[cfg(feature = "python")]
// #[pymethods]
// impl DataSymbol {
//     #[new]
//     fn py_new(addr: u64, name: String, size: u64) -> Self {
//         Self { addr, name, size }
//     }
// }
