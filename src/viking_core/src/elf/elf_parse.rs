use std::fs::File;
use std::ops::Deref;
use std::path::Path;
use std::thread::{self, ScopedJoinHandle};
use std::time::SystemTime;

use cu::pre::*;
use gimli::{EndianSlice, LittleEndian};
use goblin::container::{Container, Ctx, Endian};
use goblin::elf::dynamic::{DT_RELA, DynamicInfo};
use goblin::elf::section_header::{SHN_XINDEX, SHT_SYMTAB};
use goblin::elf::sym::{STT_COMMON, STT_FUNC, STT_OBJECT, STT_TLS};
use goblin::elf::{Dynamic, Elf, Header, ProgramHeader, RelocSection, SectionHeader, Symtab};
use itertools::Itertools;
use memmap2::{Mmap, MmapOptions};
use owning_ref::OwningHandle;
use rayon::ThreadPoolBuilder;
use rayon::prelude::*;

use crate::config;
use crate::elf::{self, slop};
use crate::ui;

/// Information of an ELF executable.
pub struct ElfInfo<TOwner: elf::StableDeref> {
    /// The handle to the borrowed mmap'ed file with parsed information
    /// that reference the mmap.
    handle: OwningHandle<TOwner, ElfInfoInner<'static>>,
    /// The address base associated with the ELF in the decompilation project
    /// context. This does not affect how relocatable addresses are loaded.
    pub address_base: u64,
}
pub type ElfInfoInMemory = ElfInfo<Vec<u8>>;
impl ElfInfoInMemory {
    /// Load information from ELF file in the decompilation project.
    ///
    /// This reads the whole ELF file, which is slower. Use `load_mmap` for
    /// faster loads.
    pub fn load(elf_path: &Path, options: ElfLoadOptions) -> cu::Result<Self> {
        let bytes = cu::check!(cu::fs::read(elf_path), "failed to open elf file")?;
        let mtime = match &options.tu_options {
            Some(_) => cu::check!(cu::fs::get_mtime(elf_path)?, "elf file does not exist")?,
            // mtime is only used when loading by units
            None => SystemTime::UNIX_EPOCH,
        };
        Self::load_imp(bytes, mtime, options)
    }
}
pub type ElfInfoMmap = ElfInfo<Mmap>;
impl ElfInfoMmap {
    /// Load information from the ELF file in the decompilation project.
    ///
    /// # Safety
    /// The underlying file must not be written to for the lifetime of the `ElfInfo`
    /// for the underlying mmap to stay valid.
    pub unsafe fn load_mmap(elf_path: &Path, options: ElfLoadOptions) -> cu::Result<Self> {
        let file = cu::check!(File::open(elf_path), "failed to open elf file")?;
        let mtime = match &options.tu_options {
            Some(_) => cu::check!(cu::fs::get_mtime(elf_path)?, "elf file does not exist")?,
            // mtime is only used when loading by units
            None => SystemTime::UNIX_EPOCH,
        };
        let mmap_options = MmapOptions::new();
        // safety: please don't modify the file at the same time :)
        let mmap = unsafe { mmap_options.map(&file) }?;
        Self::load_imp(mmap, mtime, options)
    }
}

impl<TOwner: elf::StableDeref + Deref<Target = [u8]>> elf::ElfInfo<TOwner> {
    fn load_imp(
        bytes_owner: TOwner,
        mtime: SystemTime,
        options: ElfLoadOptions,
    ) -> cu::Result<Self> {
        let address_base = options.address_base;
        let handle = OwningHandle::try_new(bytes_owner, |bytes| {
            // safety: bytes comes directly from bytes_owner.deref()
            // which cannot be null
            let bytes = unsafe { bytes.as_ref_unchecked() };
            parse(bytes, mtime, options.tu_options)
        })?;
        Ok(Self {
            handle,
            address_base,
        })
    }
}
impl<TOwner: elf::StableDeref> elf::ElfInfo<TOwner> {
    /// Get a handle to the inner data
    fn inner<'a>(&'a self) -> &'a ElfInfoInner<'a> {
        // we cannot provide direct access to `handle`, because it will allow
        // the caller to access data with static lifetime that the compiler
        // would allow to outlive the owner whose lifetime is tied
        // to ElfInfo
        &self.handle
    }
}

/// Options for [`ElfInfo::load`](crate::elf::ElfInfo::load)
pub struct ElfLoadOptions<'a> {
    /// The address base associated with the ELF in the decompilation project
    /// context. This does not affect how relocatable addresses are loaded.
    pub address_base: u64,

    /// If `Some`, the loader will attempt to use the DWARF and `compile_commands.json`
    /// to group symbols by translation units and also collect debug information
    /// such as symbol source file location.
    pub tu_options: Option<ElfLoadByUnitsOptions<'a>>,
}

/// Options for loading ELF by translation units. See [`ElfLoadOptions`]
pub struct ElfLoadByUnitsOptions<'a> {
    /// Path to `compile_commands.json` or directory containing it
    pub compdb_path: &'a Path,
}

#[rustfmt::skip]
impl<TOwner: elf::StableDeref> elf::ElfInfo<TOwner> { viking_macro::impl_accessors! {
    #![lifetime = 'own]

    /// Raw bytes of the ELF file
    pub fn bytes() -> &'own [u8] {..}

    /// Get the ELF program headers, which describes the load segments
    pub fn program_headers() -> &'own [elf::ProgramHeader] {&..}

    /// Symbols narrowed down to what we care about
    pub fn syms() -> &'own [elf::Sym] {&..}
    /// String table for resolving `st_name` in `syms`
    pub fn strtab() -> elf::Strtab<'own> {..}
    /// Map of name to symbols. There can be duplicates if the symbol is TU-scoped
    pub fn sym_names() -> &'own elf::SymbolNameMap<'own> {&..}

    /// Translation units, including symbol and source information per TU
    pub fn units() -> &'own [elf::TranslationUnit<'own>] {&..}

    // /// Section header for the .plt section
    // pub fn plt_shdr() -> &'own SectionHeader { &.. }
    /// One slot per PLT function. Each slot is in the RX segment just like
    /// a regular function, and jumps to an external library function linked at runtime.
    /// This is sorted by address
    pub fn plt() -> &'own [elf::PltSlot<'own>] {&..}
    /// Map of name to PLT functions
    pub fn plt_names() -> &'own elf::PltNameMap<'own> {&..}

    /// Global offset table. Each `(key, value)` is address of the GOT entry
    /// to the address of the symbol
    pub fn got() -> &'own elf::Got {&..}
} }

/// Data that may keep reference to the underlying elf bytes
///
/// Everything is loaded upfront. This sounds slow, but greatly simplifies the architecture and API,
/// since we don't need to worry about who loads what. This also allows us to utilize all cores
/// to parallelize loading as much as possible.
struct ElfInfoInner<'elf> {
    // we avoid storing data in a `goblin::elf::Elf` object, since we don't parse
    // all of it. This way, it's impossible to accidentally access unparsed data.
    //
    // we also currently don't store any temporary data used during parsing, like program headers
    // and section headers; although they may be added if proven useful.

    // DO NOT MAKE ANY FIELD PUBLIC
    //
    // See the reason in the `inner()` accessor above
    //
    // all accessors must be mapped through ElfInfo in elf_info.rs
    // the public documentation should also be attached there instead of here
    bytes: &'elf [u8],

    program_headers: Vec<elf::ProgramHeader>,

    syms: Vec<elf::Sym>,
    strtab: elf::Strtab<'elf>,
    sym_names: elf::SymbolNameMap<'elf>,

    units: Vec<elf::TranslationUnit<'elf>>,

    plt_shdr: elf::SectionHeader,
    plt: Vec<elf::PltSlot<'elf>>,
    plt_names: elf::PltNameMap<'elf>,

    got_shdr: elf::SectionHeader,
    got: elf::Got,
}

// OwningHandle requires the referenced type to to implement Deref so it can transparently
// deref to the inner type. In our case, this is not needed since we are not holding a guard
// type, so we implement a self-deref only to satisfy the trait requirement
impl Deref for ElfInfoInner<'static> {
    type Target = Self;
    fn deref(&self) -> &Self::Target {
        self
    }
}

/// Entry point for loading the ELF file
fn parse<'elf, 'a>(
    bytes: &'elf [u8],
    mtime: SystemTime,
    tu_options: Option<ElfLoadByUnitsOptions<'a>>,
) -> cu::Result<ElfInfoInner<'elf>> {
    // A stripped-down version of `goblin::elf::Elf::parse`, parsing only the sections that we need.
    // https://github.com/m4b/goblin/blob/86de3b4b04c49e2f80ec9ebd8f60c059b7213fb7/src/elf/mod.rs#L268
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L63

    let by_units = tu_options.is_some();
    let header = Elf::parse_header(bytes)?;
    let ctx = Ctx::new(Container::Big /*64bit*/, Endian::Little);
    // parse the section headers first since we need them for everything
    let section_headers =
        SectionHeader::parse(bytes, header.e_shoff as usize, header.e_shnum as usize, ctx)?;
    let shdr_strtab = parse_shdr_strtab(bytes, &header, &section_headers)?;
    // loading dwarf minimally is fast since the number of sections is a constant; this doesn't
    // walk it yet
    let dwarf = load_dwarf(bytes, &section_headers, shdr_strtab)?;

    // local rayon pool with a limited number of threads for:
    // 1 - avoid too much competition with other work in the program
    // 2 - there aren't enough data so more threads actually make it slower (at least on my machine)
    let local_pool = ThreadPoolBuilder::new().num_threads(4).build()?;
    // dwarf unit walking is heavy so use max 16 threads
    let num_dwarf_threads = std::thread::available_parallelism().map_or(1, |x| x.get().min(16));

    let results = thread::scope(|scope| {
        // walk the dwarf - heaviest and no dependency on the ELF, start immediately
        let unit_index_handle = scope.spawn(|| {
            if by_units {
                let _profiler = ui::profiler!("elf_parse:UnitIndex::parse");
                // walk the dwarf
                Some(slop::UnitIndex::parse(
                    &dwarf,
                    num_dwarf_threads,
                    &local_pool,
                ))
            } else {
                None
            }
        });
        // load compdb if TU info is needed
        let tuobjs_handle = scope.spawn(|| match tu_options {
            None => Ok(None),
            Some(options) => {
                let src2obj = config::load_compilation_database_src_to_obj_at(options.compdb_path)?;
                cu::Ok(Some(src2obj))
            }
        });
        // continue parsing the elf from this thread
        let (syms, strtab) = load_syms(bytes, &section_headers, ctx)?;
        let (program_headers, dynamic, dynsyms, dynrelas) = load_mini_dynamic(bytes, &header, ctx)?;

        let results = thread::scope(|scope| {
            // building the symbol name map takes very long too, build it at the same time as TU
            // resolution
            let sym_names = scope.spawn(|| {
                let _profiler = ui::profiler!("elf_parse:sym_names_map_build");
                elf::SymbolNameMap::new(strtab, &syms)
            });

            // a third heavy work is building the relationship graph between symbols
            let graph_handle = scope.spawn(|| {
                // parsing the relationship between symbols, like guard variables to the variables
                // they guard, vtable to functions and typeinfo... (these kinds of information are not
                // in the dwarf emitted by clang until very recent versions)
                if by_units {
                    let _profiler = ui::profiler!("elf_parse:SymbolRelationshipGraph::parse");
                    let graph = local_pool.install(|| {
                        slop::SymbolRelationshipGraph::parse(
                            &syms,
                            strtab,
                            &section_headers,
                            &dynrelas,
                            &dynsyms,
                        )
                    });
                    Some(graph)
                } else {
                    None
                }
            });

            // finishing off remaining elf stuff at the meantime
            let plt_shdr = find_unique_section_by_name(&section_headers, ".plt", &shdr_strtab)?;
            let plt_shdr = cu::check!(plt_shdr, "did not find .plt section")?.clone();
            let got_shdr = find_unique_section_by_name(&section_headers, ".got", &shdr_strtab)?;
            let got_shdr = cu::check!(got_shdr, "did not find .got section")?.clone();
            let (plt, plt_names, got) =
                load_full_dynamic(bytes, dynamic.as_ref(), &dynsyms, &dynrelas, &plt_shdr, ctx)?;

            // joining on TU stuff, finish resolving the TUs
            let tuobjs = join(tuobjs_handle)?;
            let unit_index = join(unit_index_handle);
            let relationship_graph = join(graph_handle);
            let units = if let Some(src2obj) = tuobjs {
                let _profiler = ui::profiler!("elf_parse:resolve_translation_units");
                let unit_index = cu::check!(unit_index.unwrap(), "failed to parse unit_index")?;
                let relationship_graph = relationship_graph.unwrap();
                let resolved = local_pool.install(|| {
                    slop::resolve_translation_units(
                        unit_index,
                        &syms,
                        strtab,
                        mtime,
                        &src2obj,
                        &relationship_graph,
                    )
                });
                let (units, num_undetermined_syms) =
                    cu::check!(resolved, "failed to resolve translation units")?;
                if num_undetermined_syms != 0 {
                    ui::print_warning_with_detail(
                        &format!("cannot determine the TU for {num_undetermined_syms} symbols!"),
                        "please ensure compile_commands.json, all objects, and the target elf are up-to-date, and the objects are built without -flto",
                    );
                }
                units
            } else {
                vec![]
            };

            // joining symbol names
            let sym_names = join(sym_names);

            cu::Ok((
                program_headers,
                sym_names,
                units,
                plt_shdr,
                plt,
                plt_names,
                got_shdr,
                got,
            ))
        });
        let (program_headers, sym_names, units, plt_shdr, plt, plt_names, got_shdr, got) = results?;

        let syms = if by_units {
            let _profiler = ui::profiler!("elf_parse:recollect_syms_by_unit");
            // recollect symbols with TU information loaded
            let mut syms2: Vec<_> = units
                .par_iter()
                .flat_map(|unit| &unit.syms)
                .cloned()
                .collect();
            cu::ensure!(syms.len() == syms2.len(), "some symbols got lost")?;
            syms2.sort_unstable_by_key(|x| x.key(strtab));
            syms2
        } else {
            syms
        };

        cu::Ok((
            program_headers,
            syms,
            strtab,
            sym_names,
            units,
            plt_shdr,
            plt,
            plt_names,
            got_shdr,
            got,
        ))
    });

    let (program_headers, syms, strtab, sym_names, units, plt_shdr, plt, plt_names, got_shdr, got) =
        results?;

    Ok(ElfInfoInner {
        bytes,
        program_headers,
        syms,
        strtab,
        sym_names,
        units,
        plt_shdr,
        plt,
        plt_names,
        got_shdr,
        got,
    })
}

fn parse_shdr_strtab<'elf>(
    bytes: &'elf [u8],
    header: &Header,
    section_headers: &[SectionHeader],
) -> cu::Result<elf::Strtab<'elf>> {
    let real_index = if header.e_shstrndx as u32 == SHN_XINDEX {
        cu::check!(section_headers.first(), "no sections found in the ELF")?.sh_link as usize
    } else {
        header.e_shstrndx as usize
    };
    let shdr = cu::check!(section_headers.get(real_index), "invalid shstrndx")?;
    cu::check!(
        elf::Strtab::new(slice_from_shdr(bytes, shdr)?),
        "invalid shdr_strtab"
    )
}

fn load_dwarf<'elf>(
    bytes: &'elf [u8],
    section_headers: &[SectionHeader],
    shdr_strtab: elf::Strtab<'elf>,
) -> cu::Result<elf::Dwarf<'elf>> {
    let dwarf = elf::Dwarf::load(|section_to_load| {
        let section_name_to_load = section_to_load.name();
        for shdr in section_headers {
            let n = shdr_strtab.get(shdr.sh_name);
            if n == section_name_to_load {
                let slice = slice_from_shdr(bytes, shdr)?;
                return cu::Ok(EndianSlice::new(slice, LittleEndian));
            }
        }
        cu::debug!("did not find dwarf section {section_name_to_load}");
        return cu::Ok(EndianSlice::new(&[], LittleEndian));
    });
    // this only fails for malformatted data. Missing data gives empty slices to gimli
    let mut dwarf = cu::check!(dwarf, "failed to load dwarf")?;
    dwarf.file_type = gimli::DwarfFileType::Main;
    Ok(dwarf)
}

fn load_syms<'elf>(
    bytes: &'elf [u8],
    section_headers: &[SectionHeader],
    ctx: Ctx,
) -> cu::Result<(Vec<elf::Sym>, elf::Strtab<'elf>)> {
    let Some(shdr) = find_unique_section_by_type(&section_headers, "SHT_SYMTAB", SHT_SYMTAB)?
    else {
        return Ok(Default::default());
    };
    let size = shdr.sh_entsize;
    let count = shdr.sh_size.checked_div(size).unwrap_or(0) as usize;
    let symtab = Symtab::parse(bytes, shdr.sh_offset as usize, count, ctx)?;
    // SYMTAB.sh_link is the strtab for symbols
    let strtab_shdr = cu::check!(
        section_headers.get(shdr.sh_link as usize),
        "symbol string table index out of bounds"
    )?;
    let strtab = cu::check!(
        elf::Strtab::new(slice_from_shdr(bytes, strtab_shdr)?),
        "invalid symbol strtab"
    )?;
    let syms = {
        let _profiler = ui::profiler!("elf_parse:useful_syms_iter");
        let mut syms = symtab
            .iter()
            .filter_map(|sym| is_symbol_useful(&sym).then(|| elf::Sym::new(sym)))
            .collect_vec();
        syms.sort_unstable_by_key(|x| x.key(strtab));
        syms
    };
    Ok((syms, strtab))
}

fn load_mini_dynamic<'elf>(
    bytes: &'elf [u8],
    header: &Header,
    ctx: Ctx,
) -> cu::Result<(
    Vec<ProgramHeader>,
    Option<Dynamic>,
    Symtab<'elf>,
    RelocSection<'elf>,
)> {
    let program_headers =
        ProgramHeader::parse(bytes, header.e_phoff as usize, header.e_phnum as usize, ctx)?;
    let dynamic = Dynamic::parse(bytes, &program_headers, ctx)?;
    let (dynamic, dynsyms, dynrelas) = match dynamic {
        Some(dynamic) => {
            let dyn_info = &dynamic.info;
            let num_syms = num_syms_from_dyn_info(bytes, dyn_info)?;
            let dynsyms = Symtab::parse(bytes, dyn_info.symtab, num_syms, ctx)?;
            let dynrelas = RelocSection::parse(bytes, dyn_info.rela, dyn_info.relasz, true, ctx)?;
            (Some(dynamic), dynsyms, dynrelas)
        }
        None => Default::default(),
    };
    Ok((program_headers, dynamic, dynsyms, dynrelas))
}

fn load_full_dynamic<'elf>(
    bytes: &'elf [u8],
    dynamic: Option<&Dynamic>,
    dynsyms: &Symtab<'elf>,
    dynrelas: &RelocSection<'elf>,
    plt_shdr: &SectionHeader,
    ctx: Ctx,
) -> cu::Result<(Vec<elf::PltSlot<'elf>>, elf::PltNameMap<'elf>, elf::Got)> {
    let Some(dynamic) = dynamic else {
        return Ok(Default::default());
    };
    let dyn_info = &dynamic.info;
    // 64 bit should use RELA most of the time, the rest of our tooling assumes it
    if dyn_info.pltrel != DT_RELA {
        cu::bail!("only DT_RELA (.dyn.rela) is supported");
    }
    let pltrelocs = RelocSection::parse(
        bytes,
        dyn_info.jmprel,
        dyn_info.pltrelsz,
        true, /*is_rela*/
        ctx,
    )?;
    // goblin leaves strtab = 0 if it's missing; if relocation exists the strtab must exist
    cu::ensure!(dyn_info.strtab != 0, "{}", dyn_info.strtab)?;
    let dynstrtab = {
        let _profiler = ui::profiler!("elf_parse:dynstrtab_build");
        elf::Strtab::new(&bytes[dyn_info.strtab..(dyn_info.strtab + dyn_info.strsz)])?
    };

    let (plt, plt_names) = {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L312
        let _profiler = ui::profiler!("elf_parse:plt_build");
        let mut plt = Vec::with_capacity(pltrelocs.len());
        for (idx, reloc) in pltrelocs.iter().enumerate() {
            // each PLT entry is 0x10 bytes, and the first (reserved) entry is twice the size
            let addr = plt_shdr.sh_addr + (idx as u64 + 2) * 0x10;
            cu::ensure!(
                addr < u32::MAX as u64,
                "plt address is too large and likely incorrect: 0x{addr:x}"
            )?;
            let addr = addr as u32;
            let sym = cu::check!(dynsyms.get(reloc.r_sym), "invalid dynsym at 0x{addr:x}")?;
            let name = dynstrtab.get(sym.st_name);
            plt.push(elf::PltSlot { offset: addr, name });
        }
        let plt_names = elf::PltNameMap::new(&plt);
        (plt, plt_names)
    };

    let got = {
        let _profiler = ui::profiler!("elf_parse:got_build");
        elf::Got::parse(dynrelas, dynsyms)?
    };
    Ok((plt, plt_names, got))
}

/// Join a scoped thread, propagating panics
fn join<T>(handle: ScopedJoinHandle<'_, T>) -> T {
    match handle.join() {
        Ok(x) => x,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

fn find_unique_section_by_name<'a>(
    section_headers: &'a [SectionHeader],
    name: &str,
    strtab: &elf::Strtab,
) -> cu::Result<Option<&'a SectionHeader>> {
    find_unique_section(section_headers, name, |shdr| {
        strtab.get(shdr.sh_name) == name
    })
}
fn find_unique_section_by_type<'a>(
    section_headers: &'a [SectionHeader],
    name: &str,
    sh_type: u32,
) -> cu::Result<Option<&'a SectionHeader>> {
    find_unique_section(section_headers, name, |shdr| shdr.sh_type == sh_type)
}

fn find_unique_section<'a, F: Fn(&SectionHeader) -> bool>(
    section_headers: &'a [SectionHeader],
    desc: &str,
    f: F,
) -> cu::Result<Option<&'a SectionHeader>> {
    let mut iter = section_headers.iter().filter(|shdr| f(shdr));
    match iter.next() {
        None => Ok(None),
        Some(shdr) => {
            // sanity check: current ELF spec only allows 1 symtab
            if iter.next().is_none() {
                return Ok(Some(shdr));
            }
            cu::bail!("multiple matching section found for {desc}");
        }
    }
}

/// Get the section bytes from the section header
fn slice_from_shdr<'a>(bytes: &'a [u8], shdr: &SectionHeader) -> cu::Result<&'a [u8]> {
    shdr.check_size(bytes.len())?;
    let start = shdr.sh_offset as usize;
    let end = start + shdr.sh_size as usize;
    cu::check!(
        bytes.get(start..end),
        "slice_from_shdr: section header range out of bounds"
    )
}

/// If a symbol is what we care about
fn is_symbol_useful(sym: &goblin::elf::Sym) -> bool {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L176
    matches!(sym.st_type(), STT_OBJECT | STT_FUNC | STT_COMMON | STT_TLS)
}

#[cu::context("failed to get number of dynamic symbols")]
fn num_syms_from_dyn_info(bytes: &[u8], dyn_info: &DynamicInfo) -> cu::Result<usize> {
    // original viking (nx-decomp-tools impl):
    // number of symbols (entries in .hash section) is stored at offset 4
    // (https://github.com/m4b/goblin/blob/86de3b4b04c49e2f80ec9ebd8f60c059b7213fb7/src/elf/mod.rs#L519)
    //
    // incorporated https://github.com/open-ead/nx-decomp-tools/pull/47/changes + PR comments
    // thanks to @https://github.com/conhlee, @https://github.com/dt-12345

    fn make_u32(bytes: &[u8], off: usize) -> cu::Result<u32> {
        // the bounds check here avoids the infinite unbounded loop at the end for DT_GNU_HASH
        let x = bytes.get(off..).and_then(|x| x.first_chunk::<4>());
        Ok(u32::from_le_bytes(*cu::check!(
            x,
            "hash table out of bounds"
        )?))
    }

    if let Some(hash_offset) = dyn_info.hash {
        // See https://github.com/m4b/goblin/blob/86de3b4b04c49e2f80ec9ebd8f60c059b7213fb7/src/elf/mod.rs#L519
        return Ok(make_u32(bytes, hash_offset as usize + 4)? as usize);
    }

    if let Some(hash_offset) = dyn_info.gnu_hash {
        // See https://github.com/m4b/goblin/blob/86de3b4b04c49e2f80ec9ebd8f60c059b7213fb7/src/elf/mod.rs#L481

        let hash_offset = hash_offset as usize;

        let buckets_num = make_u32(bytes, hash_offset)? as usize;
        let min_chain = make_u32(bytes, hash_offset + 4)? as usize;
        let bloom_size = make_u32(bytes, hash_offset + 8)? as usize;

        if buckets_num == 0 || min_chain == 0 || bloom_size == 0 {
            cu::bail!("DT_GNU_HASH is invalid");
        }

        let buckets_offset = hash_offset + 16 + bloom_size * 8;
        let mut max_chain = 0;
        for bucket in 0..buckets_num {
            let chain_off = buckets_offset + bucket * 4;
            let chain = make_u32(bytes, chain_off)? as usize;
            if max_chain < chain {
                max_chain = chain;
            }
        }
        if max_chain < min_chain {
            return Ok(min_chain as usize);
        }
        // let mut num_syms = min_chain;
        // Find the last chain within the bucket.
        let mut chain_offset = buckets_offset + buckets_num * 4 + (max_chain - min_chain) * 4;
        loop {
            let hash = make_u32(bytes, chain_offset)?;
            max_chain += 1;
            chain_offset += 4;
            if (hash & 1) != 0 {
                return Ok(max_chain as usize);
            }
        }
    }

    cu::bail!("expects either DT_HASH or DT_GNU_HASH in the ELF");
}
