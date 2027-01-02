use std::borrow::Cow;
use std::ops::Range;
use std::path::Path;

use cu::pre::*;

use goblin::elf::reloc::RelocSection;
use goblin::elf::reloc::{R_AARCH64_GLOB_DAT, R_AARCH64_RELATIVE};
use goblin::elf::sym::Symtab;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::config::Config;
use crate::elf;

/// Table for mapping name to symbol information
#[derive(Default)]
pub struct SymbolNameMap<'elf>(FxHashMap<&'elf str, SmallVec<u32, 1>>);
impl<'elf> SymbolNameMap<'elf> {
    /// Create a name map from the string table and symbols
    pub fn new(strtab: elf::Strtab<'elf>, syms: &[elf::Sym]) -> Self {
        // using SmallVec<1> since most symbols will be unique. Only use heap allocated
        // vec for symbols with non unique names
        let mut map: FxHashMap<&'elf str, SmallVec<u32, 1>> =
            FxHashMap::with_capacity_and_hasher(syms.len(), Default::default());
        for (i, sym) in syms.iter().enumerate() {
            let name = strtab.get(sym.st_name);
            let x = map.entry(name).or_default();
            if x.len() == 1 {
                cu::debug!("found symbol with duplicated name: {name}");
            }
            x.push(i as u32);
        }
        Self(map)
    }

    /// Check if the map contains the symbol name
    #[inline(always)]
    pub fn contains_name(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    /// Get symbol indices by (linkage) name. Use the ELF instance to access the symbol
    /// information
    ///
    /// If the symbol is not found, an empty slice is returned. The returned slice
    /// may contain more than one symbol if multiple TUs have internal symbols that have
    /// the same name.
    #[inline(always)]
    pub fn get(&self, name: &str) -> &[u32] {
        match self.0.get(name) {
            Some(x) => x,
            None => &[],
        }
    }
}

/// Information about a translation unit in ELF
pub struct TranslationUnit<'elf> {
    /// The path to the source file (DW_AT_NAME)
    pub source: &'elf str,
    /// Directory that the unit was compiled in. The base directory for paths in `files`
    pub comp_dir: &'elf str,
    /// Files collected for `TuSym` to resolve
    pub files: Vec<SourceFile<'elf>>,
    /// Symbols in this TU, sorted by address
    pub syms: Vec<elf::Sym>,
}
impl<'elf> TranslationUnit<'elf> {
    pub fn source_path(&self) -> &'elf Path {
        self.source.as_ref()
    }
    pub fn rel_source_path(&self, config: &Config) -> Cow<'elf, Path> {
        self.rel_source_path_to(&config.repo.root_path)
    }
    pub fn rel_source_path_display(&self, config: &Config) -> String {
        self.rel_source_path(config).to_string_lossy().into_owned()
    }
    pub fn rel_source_path_to(&self, root: impl AsRef<Path>) -> Cow<'elf, Path> {
        self.source_path().try_to_rel_from(root)
    }
}

/// File in the line table of a unit
#[derive(Clone, Copy)]
pub struct SourceFile<'elf> {
    /// Can be relative to the compilation directory
    pub dir: &'elf str,
    /// Relative to `dir`, or absolute
    pub name: &'elf str,
}

#[derive(Default)]
pub struct PltNameMap<'elf>(FxHashMap<&'elf str, u32>);
impl<'elf> PltNameMap<'elf> {
    pub fn new(plt: &[PltSlot<'elf>]) -> Self {
        Self(plt.iter().map(|x| (x.name, x.offset)).collect())
    }
    pub fn get(&self, name: &str) -> Option<PltSlot<'elf>> {
        let (name, offset) = self.0.get_key_value(name)?;
        Some(PltSlot {
            offset: *offset,
            name,
        })
    }
    pub fn contains_name(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
}

/// A PLT slot in the .plt section. Each slot has size 0x10 in the binary,
/// which are 4 instructions for jumping to a dynamically linked library function
#[derive(Clone, Copy)]
pub struct PltSlot<'elf> {
    /// Offset address of the PLT function
    pub offset: u32,
    /// The name to link to
    pub name: &'elf str,
}

#[derive(Default)]
pub struct Got(FxHashMap<u32, u32>);
impl Got {
    #[cu::context("failed to parse global offset table")]
    pub fn parse(dynrelas: &RelocSection, dynsyms: &Symtab) -> cu::Result<Self> {
        let mut map = FxHashMap::with_capacity_and_hasher(dynrelas.len(), Default::default());
        for reloc in dynrelas.iter() {
            let addend = reloc.r_addend.unwrap();
            let value = match reloc.r_type {
                R_AARCH64_GLOB_DAT => {
                    let sym = cu::check!(dynsyms.get(reloc.r_sym), "invalid symbol index")?;
                    sym.st_value.wrapping_add_signed(addend)
                }
                R_AARCH64_RELATIVE => {
                    // This should be Delta(S) + A.
                    // Delta(S) is always 0 since the address are not relocated
                    addend as u64
                }
                _ => continue,
            };
            cu::ensure!(
                reloc.r_offset < u32::MAX as u64,
                "relocated offset is too big and unlikely to be correct: {value}"
            )?;
            cu::ensure!(
                value < u32::MAX as u64,
                "relocated value is too big and unlikely to be correct: {value}"
            )?;
            map.insert(reloc.r_offset as u32, value as u32);
        }
        Ok(Self(map))
    }

    /// Get the symbol address from the address of its GOT entry
    pub fn get(&self, got_offset: u32) -> Option<u32> {
        self.0.get(&got_offset).copied()
    }
}

/// A range of bytes of a symbol in the ELF based on virtual address
#[derive(Clone, Copy, Deref)]
pub struct VBytes<'elf> {
    /// The bytes that make up the code for this function.
    #[deref]
    pub bytes: &'elf [u8],
    /// The virtual address of the function in its containing executable.
    /// *Note*: does not contain the base address (per defined in the config file).
    pub addr: u32,
}
impl VBytes<'_> {
    #[inline(always)]
    pub fn addr_range(&self) -> Range<u32> {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L48
        self.addr..(self.addr + self.bytes.len() as u32)
    }
}
