use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::fs::File;
use std::ops::Range;

use colored::Colorize;
use cu::pre::*;
use goblin::elf::{Elf, Sym};
use memmap2::Mmap;
use owning_ref::OwningHandle;
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use rustc_hash::FxHashMap;

use crate::{demangle, fl, ui};

#[derive(Deref)]
pub struct OwnedElf {
    #[deref]
    pub(crate) handle: OwningHandle<Box<(File, Mmap)>, Box<Elf<'static>>>,
    pub address_base: u64,
}

pub struct Function<'a> {
    /// The ELF this function comes from.
    pub owner_elf: &'a OwnedElf,
    /// The virtual address of the function in its containing executable.
    /// *Note*: does not contain the base address (per defined in the config file).
    pub addr: u64,
    /// The bytes that make up the code for this function.
    pub code: &'a [u8],
}
impl Function<'_> {
    #[inline]
    pub fn get_addr_range(&self) -> Range<u64> {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L48
        self.addr..(self.addr + self.code.len() as u64)
    }
}

#[derive(Constructor, Deref)]
pub struct SymbolTableByName<'a>(HashMap<&'a str, Sym>);
impl<'a> SymbolTableByName<'a> {
    /// Filter the data symbol map to only what's defined in the ELF, and populate the `size`
    /// field.
    ///
    /// Note that sizes are not checked against current values.
    pub fn hydrate_data_symbols(&self, map: &fl::DataSymbolMap) -> fl::DataSymbolMap {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/checks.rs#L34
        let symbols = map.as_slice().iter().filter_map(|data_sym| {
            self.get(data_sym.name.as_str()).map(|sym| {
                let mut new_data_sym = data_sym.clone();
                assert!(sym.st_size <= u32::MAX as u64);
                new_data_sym.size = sym.st_size as u32;
                new_data_sym
            })
        });
        // unchecked: since the original copy is sorted, filtering
        // keeps it sorted
        fl::DataSymbolMap::new_unchecked(symbols.collect())
    }

    /// Filter a list of functions to only functions that appear in the symbol table
    pub fn filter_functions(&self, info_list: &fl::InfoList) -> fl::InfoList {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/functions.rs#L282
        fl::InfoList::new(
            info_list
                .iter()
                .filter(|function| self.contains_key(function.name()))
                .cloned()
                .collect(),
        )
    }

    /// Search for a symbol based on a query.
    ///
    /// If `prefer_exact` is `true` and `query` matches a symbol exactly,
    /// that symbol will be the only value returned.
    ///
    /// Otherwise, find all entries whose mangled or demangled name contains the query
    pub fn fuzzy_search<'s>(&'s self, query: &str, prefer_exact: bool) -> Vec<(&'a str, &'s Sym)> {
        if prefer_exact {
            // exact match
            if let Some((name, info)) = self.get_key_value(query) {
                return vec![(name, info)];
            }
        }

        // all-substring/demangle search
        self.0
            .par_iter()
            .filter_map(|(name, info)| {
                if demangle::raw_or_demangled_contains(name, query) {
                    Some((*name, info))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Interactively select from a list of symtab matches
    pub fn interactive_select<'s>(
        &'s self,
        query: &str,
        candidates: &[(&'a str, &'s Sym)],
        description: &str,
    ) -> cu::Result<(&'a str, &'s Sym)> {
        let match_word = if candidates.len() == 1 {
            "match"
        } else {
            "matches"
        };
        let prompt = format!(
            "{} is ambiguous in {} (found {} {match_word}); did you mean:",
            query.dimmed(),
            description.red(),
            candidates.len()
        );
        let selected = ui::interactive_select(&prompt, candidates, |(name, _)| {
            ui::format_symbol_name(name)
        })?;
        match selected {
            None => cu::bail!(
                "no match for {} in {}",
                ui::format_symbol_name(query),
                description.red()
            ),
            Some(info) => Ok(*info),
        }
    }
}

pub type SymbolTableByAddr = FxHashMap<u64, Sym>;
pub type AddrToNameMap<'a> = FxHashMap<u64, &'a str>;
pub type GlobDataTable = FxHashMap<u64, u64>;

pub struct SymbolStringTable<'elf> {
    pub bytes: &'elf [u8],
}

impl<'elf> SymbolStringTable<'elf> {
    pub fn get_string(&self, offset: usize) -> &'elf str {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L166
        unsafe {
            std::str::from_utf8_unchecked(
                CStr::from_ptr(self.bytes[offset..self.bytes.len()].as_ptr() as *const c_char)
                    .to_bytes(),
            )
        }
    }
}

pub type Addr2LineContext =
    addr2line::Context<addr2line::gimli::EndianRcSlice<addr2line::gimli::RunTimeEndian>>;
