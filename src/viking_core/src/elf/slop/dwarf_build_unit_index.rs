//! Walk the DWARF debug info to find which unit each address belongs to, and the source line
//!
//! - Functions are matched with the address ranges on the root DIE of each unit.
//! - Variables are matched with the address in their DIEs, which requires walking the entire
//!   `.debug_info`. `.debug_pubnames` can't be used to shortcut this, because LLVM only keeps one
//!   entry per qualified name in a unit (e.g. only one of the `sInstance`s in different functions).
//!
//! This is the slowest part of loading the ELF, so it is optimized more than the rest:
//! - The threads write to buffers allocated ahead of time, instead of allocating for each unit. The
//!   first allocations in a new thread are very slow, because the kernel has to zero an entire huge
//!   page (2MB on Linux) for each new region of the heap that the allocator uses.
//! - Most of it does not use gimli. DIEs that are not needed are skipped with a precomputed size.
//! - Reading malformed data panics instead of returning an error for each read, see [`Input`]. The
//!   panics are converted to an error in [`parse_units`].

use std::any::Any;
use std::cmp::Reverse;
use std::ffi::CStr;
use std::hint::black_box;
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use cu::pre::*;
use gimli::{DwAt, DwForm, Dwarf, EndianSlice, LittleEndian, Section, constants as dw};
use rayon::prelude::*;

use crate::elf::SourceFile;
use crate::elf::slop::TuIndex;

type Slice<'a> = EndianSlice<'a, LittleEndian>;

/// Maps addresses to units. This does not depend on the symbol table.
///
/// Weak (COMDAT) symbols belong to the TU whose copy was kept by the linker, which is the first one in
/// link order. For functions, the ranges of discarded copies start at 0, and are not included here. For
/// data, all copies have the address of the one that was kept, so the first unit in `variables` with
/// the address is the one it belongs to.
pub struct UnitIndex<'elf> {
    /// Units in link order
    pub units: Vec<UnitInfo<'elf>>,
    /// Sorted `(start, end, unit)`, from all units
    pub ranges: Vec<(u64, u64, TuIndex)>,
    /// Sorted `(address, unit)`, from all units
    pub variables: Vec<(u64, TuIndex)>,
    /// Files and lines of the units, from each thread
    buffers: Vec<Buffers<'elf>>,
}

impl<'elf> UnitIndex<'elf> {
    /// Walk the debug info and build the index. It is an error if there is no debug info.
    ///
    /// The walk uses `num_threads` new threads. More is not always faster: on a 32-thread machine, 16
    /// was faster than 32. `pool` is only used for sorting at the end.
    pub fn parse(
        dwarf: &Dwarf<Slice<'elf>>,
        num_threads: usize,
        pool: &rayon::ThreadPool,
    ) -> cu::Result<Self> {
        let outputs = parse_units(dwarf, num_threads)?;
        let mut units = Vec::with_capacity(outputs.iter().map(|x| x.units.len()).sum());
        let mut ranges = Vec::with_capacity(outputs.iter().map(|x| x.ranges.len()).sum());
        let mut variables = Vec::with_capacity(outputs.iter().map(|x| x.variables.len()).sum());
        let mut buffers = Vec::with_capacity(outputs.len());
        for output in outputs {
            units.extend(output.units);
            ranges.extend(output.ranges);
            variables.extend(output.variables);
            buffers.push(output.buffers);
        }
        if units.is_empty() {
            cu::bail!("the ELF has no debug info");
        }
        units.sort_unstable_by_key(|x| x.index);
        pool.join(
            || ranges.par_sort_unstable(),
            || variables.par_sort_unstable(),
        );
        Ok(Self {
            units,
            ranges,
            variables,
            buffers,
        })
    }

    /// Get the files in the line table of the unit. The first one is for [`SourceLine::file`] 1
    pub fn files(&self, unit: &UnitInfo<'elf>) -> &[SourceFile<'elf>] {
        let files = &self.buffers[unit.buffer].files;
        &files[unit.files.clone()]
    }

    /// Get where the functions and variables in the unit are defined, sorted by address
    pub fn lines(&self, unit: &UnitInfo<'elf>) -> &[(u64, SourceLine)] {
        let lines = &self.buffers[unit.buffer].lines;
        &lines[unit.lines.clone()]
    }
}

/// Information about one unit from the debug info
pub struct UnitInfo<'elf> {
    index: TuIndex,
    /// Path to the source file (`DW_AT_name`)
    pub source: &'elf str,
    /// Directory that the unit was compiled in
    pub comp_dir: &'elf str,
    /// Which one of `UnitIndex::buffers` the ranges below are for
    buffer: usize,
    files: Range<usize>,
    lines: Range<usize>,
}

/// Source location of a definition.
///
/// For static data members, this is the declaration in the class. clang 4 does not output the
/// location of the definition for those
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceLine {
    /// Raw file number in DWARF 4, which starts from 1. The index in [`UnitIndex::files`] is 1 less.
    /// This may not be the source file of the unit, for example for inline functions
    pub file: u32,
    pub line: u32,
}

/// Files and lines of all units parsed by one thread
struct Buffers<'elf> {
    files: Vec<SourceFile<'elf>>,
    lines: Vec<(u64, SourceLine)>,
}

/// Output of one thread
struct Output<'elf> {
    units: Vec<UnitInfo<'elf>>,
    /// See [`UnitIndex::ranges`]
    ranges: Vec<(u64, u64, TuIndex)>,
    /// See [`UnitIndex::variables`]
    variables: Vec<(u64, TuIndex)>,
    /// Index of `buffers` in [`UnitIndex::buffers`]
    buffer: usize,
    buffers: Buffers<'elf>,
    // These are not part of the output, and are only here to reuse the allocations
    abbrevs: AbbrevTable,
    dirs: Vec<&'elf str>,
}

impl<'elf> Output<'elf> {
    /// Allocate the buffers for one thread. This must **not** be called in the thread itself, see the
    /// top of this file for why.
    ///
    /// The capacities are only estimates, with some room since the threads don't get the same amount
    /// of work. It is fine if they are exceeded, just slower
    fn new(dwarf: &Dwarf<Slice<'elf>>, buffer: usize, num_threads: usize) -> Self {
        let debug_info = dwarf.debug_info.reader().len() / num_threads;
        let debug_line = dwarf.debug_line.reader().len() / num_threads;
        Self {
            units: Vec::with_capacity(debug_info / (16 << 10)),
            ranges: Vec::with_capacity(debug_info / (1 << 10)),
            variables: Vec::with_capacity(debug_info / (2 << 10)),
            buffer,
            buffers: Buffers {
                files: Vec::with_capacity(debug_line / 64),
                lines: Vec::with_capacity(debug_info / 320),
            },
            abbrevs: AbbrevTable {
                abbrevs: Vec::with_capacity(1 << 10),
                ops: Vec::with_capacity(1 << 10),
                attr_ranges: Vec::with_capacity(1 << 10),
                attrs: Vec::with_capacity(8 << 10),
            },
            dirs: Vec::with_capacity(1 << 8),
        }
    }
}

/// Parse all units. Each thread returns the units that it parsed, in arbitrary order
fn parse_units<'elf>(
    dwarf: &Dwarf<Slice<'elf>>,
    num_threads: usize,
) -> cu::Result<Vec<Output<'elf>>> {
    let num_threads = num_threads.max(1);
    let debug_info = dwarf.debug_info.reader().slice();
    let chunks = split_by_page_table(debug_info);
    let next_chunk = AtomicUsize::new(0);
    let units = OnceLock::new();
    let next_unit = AtomicUsize::new(0);

    let worker = |mut out: Output<'elf>| {
        // Load all pages into memory first. If multiple threads do this while parsing, they slow each
        // other down
        while let Some(chunk) = chunks.get(next_chunk.fetch_add(1, Ordering::Relaxed)) {
            for byte in chunk.iter().step_by(PAGE_SIZE) {
                black_box(*byte);
            }
        }
        // The size varies a lot between units. Start with the largest ones, so the threads don't have
        // to wait for a large one at the end
        let units = units.get_or_init(|| {
            let mut units = find_units(debug_info)?;
            units.sort_unstable_by_key(|(_, unit)| Reverse(unit.len()));
            Some(units)
        });
        let units = cu::check!(
            units.as_ref(),
            "invalid unit length (64-bit DWARF is not supported)"
        )?;
        while let Some(&(i, unit)) = units.get(next_unit.fetch_add(1, Ordering::Relaxed)) {
            let parsed = parse_unit(dwarf, i, unit, &mut out);
            cu::check!(parsed, "failed to parse debug info of unit {i}")?;
        }
        cu::Ok(out)
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..num_threads)
            .map(|i| {
                let out = Output::new(dwarf, i, num_threads);
                let worker = &worker;
                scope.spawn(move || worker(out))
            })
            .collect();
        // join all of them before returning, otherwise the scope panics if there is another panic
        let results: Vec<_> = handles.into_iter().map(|x| x.join()).collect();
        let results = results.into_iter().map(|result| match result {
            Ok(x) => x,
            Err(panic) => cu::bail!("malformed debug info: {}", panic_message(&*panic)),
        });
        results.collect()
    })
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    match panic.downcast_ref::<String>() {
        Some(x) => x,
        None => panic.downcast_ref::<&str>().unwrap_or(&"unknown error"),
    }
}

/// Page size to assume. If the actual one is larger, some reads are redundant but that's all
const PAGE_SIZE: usize = 4 << 10;

/// Split the bytes at every 2MB of address, which is what one page table covers. Threads block each
/// other when loading pages in the same page table
fn split_by_page_table(mut bytes: &[u8]) -> Vec<&[u8]> {
    const SIZE: usize = 2 << 20;
    let mut out = Vec::with_capacity(bytes.len() / SIZE + 2);
    while !bytes.is_empty() {
        let len = SIZE - bytes.as_ptr().addr() % SIZE;
        let (chunk, rest) = bytes.split_at(len.min(bytes.len()));
        out.push(chunk);
        bytes = rest;
    }
    out
}

/// Split `.debug_info` into units, which includes the header. The index is in link order.
///
/// Returns `None` if the length of a unit is invalid
fn find_units(debug_info: &[u8]) -> Option<Vec<(TuIndex, &[u8])>> {
    let mut out = vec![];
    let mut rest = debug_info;
    while !rest.is_empty() {
        // the length does not include itself. This is u32::MAX for 64-bit DWARF, which is too large
        let len = u32::from_le_bytes(*rest.first_chunk()?) as usize + 4;
        let (unit, tail) = rest.split_at_checked(len)?;
        out.push((out.len() as TuIndex, unit));
        rest = tail;
    }
    Some(out)
}

/// Parse one unit and add it to the output
fn parse_unit<'elf>(
    dwarf: &Dwarf<Slice<'elf>>,
    index: TuIndex,
    unit: &[u8],
    out: &mut Output<'elf>,
) -> cu::Result<()> {
    // skip the length
    let mut input = Input::new(unit, 4);
    let version = input.u16();
    let abbrev_offset = input.u32() as usize;
    let address_size = input.u8();
    if !(2..=4).contains(&version) || address_size != 8 {
        cu::bail!("unsupported DWARF version {version} with address size {address_size}");
    }
    let abbrevs = &mut out.abbrevs;
    abbrevs.parse(dwarf.debug_abbrev.reader().slice(), abbrev_offset, version);

    let debug_str = dwarf.debug_str.reader().slice();
    let mut source = "";
    let mut comp_dir = "";
    let mut low_pc = 0;
    let mut high_pc = None;
    let mut ranges_offset = None;
    let mut line_program = None;
    let root = input.uleb() as usize;
    for &(name, form) in abbrevs.attrs(root) {
        match (name, form) {
            (dw::DW_AT_name, dw::DW_FORM_strp) => {
                source = Input::new(debug_str, input.u32() as usize).str();
            }
            (dw::DW_AT_comp_dir, dw::DW_FORM_strp) => {
                comp_dir = Input::new(debug_str, input.u32() as usize).str();
            }
            (dw::DW_AT_stmt_list, dw::DW_FORM_sec_offset) => {
                line_program = Some(input.u32() as usize);
            }
            (dw::DW_AT_low_pc, dw::DW_FORM_addr) => low_pc = input.u64(),
            (dw::DW_AT_high_pc, dw::DW_FORM_addr) => high_pc = Some(input.u64()),
            (dw::DW_AT_high_pc, dw::DW_FORM_data4) => {
                // offset from low_pc, which is always before high_pc
                high_pc = Some(low_pc + input.u32() as u64)
            }
            (dw::DW_AT_ranges, dw::DW_FORM_sec_offset) => {
                ranges_offset = Some(gimli::RangeListsOffset(input.u32() as usize));
            }
            _ => input.skip_form(form, version),
        }
    }

    if let Some(offset) = ranges_offset {
        let encoding = gimli::Encoding {
            address_size,
            format: gimli::Format::Dwarf32,
            version,
        };
        let base = gimli::DebugAddrBase(0);
        let mut iter = dwarf
            .ranges
            .ranges(offset, encoding, low_pc, &dwarf.debug_addr, base)?;
        while let Some(range) = iter.next()? {
            // discarded by the linker if it starts at 0
            if range.begin != 0 {
                out.ranges.push((range.begin, range.end, index));
            }
        }
    } else if let Some(high_pc) = high_pc
        && low_pc != 0
    {
        out.ranges.push((low_pc, high_pc, index));
    }

    let Buffers { files, lines } = &mut out.buffers;
    let lines_start = lines.len();
    // The tree structure is not needed, so null entries (end of children) are just skipped
    while input.pos < unit.len() {
        let die = input.pos;
        let abbrev = abbrevs.abbrevs[input.uleb() as usize];
        for op in &abbrevs.ops[abbrev.ops.0 as usize..abbrev.ops.1 as usize] {
            input.skip(op.skip as usize);
            match op.kind {
                OpKind::Skip(form) => input.skip_variable_form(form),
                OpKind::Location => {
                    let len = input.uleb() as usize;
                    let expr = &unit[input.pos..input.pos + len];
                    input.skip(len);
                    if let Some(addr) = parse_static_address(expr) {
                        out.variables.push((addr, index));
                        lines.extend(find_line(unit, die, abbrevs, version).map(|x| (addr, x)));
                    }
                }
                OpKind::LowPc => {
                    let addr = input.u64();
                    // discarded by the linker if it is 0
                    if addr != 0 {
                        lines.extend(find_line(unit, die, abbrevs, version).map(|x| (addr, x)));
                    }
                }
            }
        }
        input.skip(abbrev.skip as usize);
    }
    lines[lines_start..].sort_unstable();
    let files_start = files.len();
    if let Some(offset) = line_program {
        let debug_line = dwarf.debug_line.reader().slice();
        cu::check!(
            parse_files(debug_line, offset, comp_dir, &mut out.dirs, files),
            "failed to parse the files in the line table"
        )?;
    }

    out.units.push(UnitInfo {
        index,
        source,
        comp_dir,
        buffer: out.buffer,
        files: files_start..files.len(),
        lines: lines_start..lines.len(),
    });
    Ok(())
}

/// Get the files in the line table of a unit. `dirs` is only used to reuse the allocation.
///
/// gimli can also do this, but it is slower, because it allocates a large entry for each file
fn parse_files<'elf>(
    debug_line: &'elf [u8],
    offset: usize,
    comp_dir: &'elf str,
    dirs: &mut Vec<&'elf str>,
    files: &mut Vec<SourceFile<'elf>>,
) -> cu::Result<()> {
    // skip the length
    let mut input = Input::new(debug_line, offset + 4);
    let version = input.u16();
    if !(2..=4).contains(&version) {
        cu::bail!("unsupported line table version: {version}");
    }
    // header_length, minimum_instruction_length
    input.skip(4 + 1);
    if version == 4 {
        // maximum_operations_per_instruction
        input.skip(1);
    }
    // default_is_stmt, line_base, line_range
    input.skip(3);
    // standard_opcode_lengths, which does not have an entry for opcode 0
    let opcode_base = input.u8();
    input.skip(opcode_base.saturating_sub(1) as usize);

    // directory 0 is the compilation directory, and is not in the table
    dirs.clear();
    dirs.push(comp_dir);
    loop {
        let dir = input.str();
        if dir.is_empty() {
            break;
        }
        dirs.push(dir);
    }
    loop {
        let name = input.str();
        if name.is_empty() {
            return Ok(());
        }
        let dir = dirs[input.uleb() as usize];
        // modified time and size
        input.skip_leb();
        input.skip_leb();
        files.push(SourceFile { dir, name });
    }
}

/// Find where the function or variable is defined, given the offset of its DIE in the unit.
///
/// The DIE refers to another one if there is a separate declaration, or if the function is also
/// inlined somewhere. The file and line are each only specified if different from what is referred
/// to, so they can come from different DIEs
fn find_line(unit: &[u8], die: usize, abbrevs: &AbbrevTable, version: u16) -> Option<SourceLine> {
    let mut file = None;
    let mut line = None;
    let mut input = Input::new(unit, die);
    // concrete function -> abstract function -> declaration. The limit is only for bad input
    for _ in 0..4 {
        let mut next = None;
        let code = input.uleb() as usize;
        for &(name, form) in abbrevs.attrs(code) {
            match name {
                dw::DW_AT_decl_file => {
                    let value = input.unsigned(form);
                    file = file.or(Some(value));
                }
                dw::DW_AT_decl_line => {
                    let value = input.unsigned(form);
                    line = line.or(Some(value));
                }
                dw::DW_AT_specification | dw::DW_AT_abstract_origin if form == dw::DW_FORM_ref4 => {
                    next = Some(input.u32() as usize);
                }
                _ => input.skip_form(form, version),
            }
        }
        if let (Some(file), Some(line)) = (file, line) {
            return Some(SourceLine { file, line });
        }
        input = Input::new(unit, next?);
    }
    None
}

/// Get the address from a `DW_OP_addr <addr>` location expression, optionally followed by adding an
/// offset (used for merged globals). This is `DW_OP_plus_uconst <offset>`, or
/// `DW_OP_constu <offset>, DW_OP_plus` in clang 3.9.
///
/// Returns `None` for other expressions, and for variables discarded by the linker
fn parse_static_address(expr: &[u8]) -> Option<u64> {
    if *expr.first()? != dw::DW_OP_addr.0 {
        return None;
    }
    let mut input = Input::new(expr, 1);
    let addr = input.u64();
    if addr == 0 {
        return None;
    }
    if input.pos == expr.len() {
        return Some(addr);
    }
    let op = gimli::DwOp(input.u8());
    if !matches!(op, dw::DW_OP_plus_uconst | dw::DW_OP_constu) {
        return None;
    }
    let offset = input.uleb();
    let expected_rest: &[u8] = match op {
        dw::DW_OP_constu => &[dw::DW_OP_plus.0],
        _ => &[],
    };
    (&expr[input.pos..] == expected_rest).then_some(addr + offset)
}

/// Attribute that can't be skipped by adding a fixed size
#[derive(Clone, Copy)]
struct Op {
    /// Total size of the attributes between the previous op and this one
    skip: u32,
    kind: OpKind,
}

#[derive(Clone, Copy)]
enum OpKind {
    /// Not needed, only find the size to skip it
    Skip(VariableForm),
    /// Location of a variable, as an expression
    Location,
    /// Start of a function with code, i.e. not a declaration
    LowPc,
}

#[derive(Clone, Copy)]
enum VariableForm {
    Leb,
    /// Prefixed by the length as LEB128
    Block,
    Block1,
    Block2,
    Block4,
    String,
}

enum FormSize {
    Fixed(u32),
    Variable(VariableForm),
}

#[inline]
fn form_size(form: DwForm, version: u16) -> FormSize {
    use FormSize::*;
    match form {
        dw::DW_FORM_flag_present => Fixed(0),
        dw::DW_FORM_data1 | dw::DW_FORM_ref1 | dw::DW_FORM_flag => Fixed(1),
        dw::DW_FORM_data2 | dw::DW_FORM_ref2 => Fixed(2),
        dw::DW_FORM_data4 | dw::DW_FORM_ref4 | dw::DW_FORM_strp | dw::DW_FORM_sec_offset => {
            Fixed(4)
        }
        dw::DW_FORM_addr | dw::DW_FORM_data8 | dw::DW_FORM_ref8 | dw::DW_FORM_ref_sig8 => Fixed(8),
        // this was the size of an address in DWARF 2
        dw::DW_FORM_ref_addr => Fixed(if version == 2 { 8 } else { 4 }),
        dw::DW_FORM_udata | dw::DW_FORM_sdata | dw::DW_FORM_ref_udata => {
            Variable(VariableForm::Leb)
        }
        dw::DW_FORM_exprloc | dw::DW_FORM_block => Variable(VariableForm::Block),
        dw::DW_FORM_block1 => Variable(VariableForm::Block1),
        dw::DW_FORM_block2 => Variable(VariableForm::Block2),
        dw::DW_FORM_block4 => Variable(VariableForm::Block4),
        dw::DW_FORM_string => Variable(VariableForm::String),
        _ => panic!("unsupported attribute form {form}"),
    }
}

#[derive(Clone, Copy, Default)]
struct Abbrev {
    /// Range in `AbbrevTable::ops`. This is empty for most DIEs, so they are skipped quickly
    ops: (u32, u32),
    /// Total size of the attributes after the last op
    skip: u32,
}

/// Abbreviations (the layout of DIEs) of one unit
struct AbbrevTable {
    /// Index is the abbreviation code. 0 is for null entries, which have no attributes
    abbrevs: Vec<Abbrev>,
    ops: Vec<Op>,
    /// Range in `attrs`, with the same index as `abbrevs`
    attr_ranges: Vec<(u32, u32)>,
    attrs: Vec<(DwAt, DwForm)>,
}

impl AbbrevTable {
    /// Replace the content with the abbreviations at the offset
    fn parse(&mut self, debug_abbrev: &[u8], offset: usize, version: u16) {
        self.abbrevs.clear();
        self.ops.clear();
        self.attr_ranges.clear();
        self.attrs.clear();
        self.abbrevs.push(Default::default());
        self.attr_ranges.push(Default::default());

        let mut input = Input::new(debug_abbrev, offset);
        loop {
            let code = input.uleb();
            if code == 0 {
                return;
            }
            assert!(
                code == self.abbrevs.len() as u64,
                "abbreviation codes are not sequential"
            );
            let tag = gimli::DwTag(input.uleb() as u16);
            input.skip(1); // has_children
            let ops_start = self.ops.len() as u32;
            let attrs_start = self.attrs.len() as u32;
            let mut skip = 0;
            loop {
                let name = DwAt(input.uleb() as u16);
                let form = DwForm(input.uleb() as u16);
                if name.0 == 0 && form.0 == 0 {
                    break;
                }
                self.attrs.push((name, form));
                let kind = match (tag, name, form) {
                    (dw::DW_TAG_variable, dw::DW_AT_location, dw::DW_FORM_exprloc) => {
                        OpKind::Location
                    }
                    (dw::DW_TAG_subprogram, dw::DW_AT_low_pc, dw::DW_FORM_addr) => OpKind::LowPc,
                    _ => match form_size(form, version) {
                        FormSize::Fixed(size) => {
                            skip += size;
                            continue;
                        }
                        FormSize::Variable(form) => OpKind::Skip(form),
                    },
                };
                self.ops.push(Op { skip, kind });
                skip = 0;
            }
            self.abbrevs.push(Abbrev {
                ops: (ops_start, self.ops.len() as u32),
                skip,
            });
            self.attr_ranges
                .push((attrs_start, self.attrs.len() as u32));
        }
    }

    #[inline]
    fn attrs(&self, code: usize) -> &[(DwAt, DwForm)] {
        let (start, end) = self.attr_ranges[code];
        &self.attrs[start as usize..end as usize]
    }
}

/// Reads little endian values. **Panics** if the input is malformed or out of bounds
struct Input<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Input<'a> {
    #[inline]
    fn new(bytes: &'a [u8], pos: usize) -> Self {
        Self { bytes, pos }
    }

    /// Can skip past the end, in which case the next read panics
    #[inline]
    fn skip(&mut self, len: usize) {
        self.pos += len;
    }

    #[inline]
    fn array<const N: usize>(&mut self) -> [u8; N] {
        let out = *self.bytes[self.pos..]
            .first_chunk()
            .expect("unexpected end of data");
        self.pos += N;
        out
    }

    #[inline]
    fn u8(&mut self) -> u8 {
        let out = self.bytes[self.pos];
        self.pos += 1;
        out
    }

    #[inline]
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.array())
    }

    #[inline]
    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.array())
    }

    #[inline]
    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.array())
    }

    /// Read an unsigned LEB128
    #[inline]
    fn uleb(&mut self) -> u64 {
        let first = self.u8();
        if first < 0x80 {
            return first as u64;
        }
        let mut out = first as u64 & 0x7f;
        let mut shift = 7;
        loop {
            let byte = self.u8();
            assert!(shift < 64, "LEB128 value is too large");
            out |= (byte as u64 & 0x7f) << shift;
            if byte < 0x80 {
                return out;
            }
            shift += 7;
        }
    }

    #[inline]
    fn skip_leb(&mut self) {
        while self.u8() >= 0x80 {}
    }

    /// Read a nul-terminated string
    #[inline]
    fn str(&mut self) -> &'a str {
        let out = CStr::from_bytes_until_nul(&self.bytes[self.pos..]);
        let out = out.expect("string is not nul-terminated");
        self.pos += out.count_bytes() + 1;
        out.to_str().expect("string is not utf-8")
    }

    #[inline]
    fn unsigned(&mut self, form: DwForm) -> u32 {
        match form {
            dw::DW_FORM_data1 => self.u8() as u32,
            dw::DW_FORM_data2 => self.u16() as u32,
            dw::DW_FORM_data4 => self.u32(),
            dw::DW_FORM_udata => self.uleb() as u32,
            _ => panic!("unsupported form for unsigned value: {form}"),
        }
    }

    #[inline]
    fn skip_form(&mut self, form: DwForm, version: u16) {
        match form_size(form, version) {
            FormSize::Fixed(size) => self.skip(size as usize),
            FormSize::Variable(form) => self.skip_variable_form(form),
        }
    }

    #[inline]
    fn skip_variable_form(&mut self, form: VariableForm) {
        let len = match form {
            VariableForm::Leb => return self.skip_leb(),
            VariableForm::Block => self.uleb() as usize,
            VariableForm::Block1 => self.u8() as usize,
            VariableForm::Block2 => self.u16() as usize,
            VariableForm::Block4 => self.u32() as usize,
            VariableForm::String => {
                self.str();
                return;
            }
        };
        self.skip(len);
    }
}
