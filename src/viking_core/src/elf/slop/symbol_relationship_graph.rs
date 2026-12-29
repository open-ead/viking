//! Infer the translation unit (TU) of data symbols without debug info from other symbols

use goblin::elf::reloc::{R_AARCH64_ABS64, R_AARCH64_RELATIVE};
use goblin::elf::{RelocSection, SectionHeader, Symtab};
use goblin::elf64::section_header::SHF_MERGE;
use goblin::elf64::sym::{STB_WEAK, STT_FUNC, STT_OBJECT};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::elf;

/// Index in the `syms` passed to [`SymbolRelationshipGraph::parse`].
///
/// This is **not** the index in the ELF symbol table, unless `syms` is the entire symbol table. It
/// is also not `st_name`, which is the offset of the name in the string table.
pub type SymIndex = u32;

/// Index of a TU in link order, or [`NO_TU`]
pub type TuIndex = u32;

/// The TU is not known
pub const NO_TU: TuIndex = TuIndex::MAX;

/// Graph where the nodes are symbols, and an edge from A to B means the TU of B tells something about
/// the TU of A.
///
/// ```text
/// guard ==================> variable
///
/// typeinfo name ==> typeinfo ==> vtable ==> key function        (strong or local vtable)
///                                  ^
///                            VTT ==+
///
/// typeinfo name ==> typeinfo --> vtable --> all weak functions  (weak vtable)
///
/// ==> same TU     --> only limits which TUs it can be in
/// ```
///
/// This also relies on the linker placing the sections of each TU in link order: in each output
/// section, the TU index never decreases as the address increases. So the known symbols before and
/// after a symbol limit which TUs it can be in. If there is only one, then the symbol is matched even
/// without any edge.
///
/// The functions here take `owners`, which is the TU of each symbol, in the same order as `syms`.
pub struct SymbolRelationshipGraph {
    /// Data symbols in each output section, sorted by address.
    ///
    /// The outer list is in no particular order, and its index is **not** the ELF section index.
    /// Mergeable sections are not included
    sections: Vec<Vec<SymIndex>>,
    /// `(from, to)` for each [`EdgeKind`]
    edges: [Vec<(SymIndex, SymIndex)>; EdgeKind::COUNT],
}

#[derive(Clone, Copy)]
enum EdgeKind {
    /// Guard variable -> the variable. They are emitted together
    Guard,
    /// Strong or local vtable -> key function, which is the first non-pure and non-inline virtual
    /// function of the class. They are emitted together
    KeyFunction,
    /// VTT (vtables used during construction, for virtual inheritance) -> vtable. They are emitted
    /// together
    Vtt,
    /// Strong or local typeinfo -> vtable. They are emitted together
    Typeinfo,
    /// Typeinfo name -> typeinfo. They are emitted together
    TypeinfoName,
    /// Weak vtable -> each of the weak virtual functions.
    ///
    /// A TU that emits the vtable also emits all of these functions, but those could have been
    /// emitted by an earlier TU. So the vtable is in the same TU as the last one, or a later TU
    WeakVtable,
    /// Weak typeinfo -> vtable.
    ///
    /// A TU that emits the vtable also emits the typeinfo, but that could have been emitted by an
    /// earlier TU without the vtable, for example for a derived class. So the typeinfo is in the same
    /// TU, or an earlier TU
    WeakTypeinfo,
}

impl EdgeKind {
    const COUNT: usize = Self::WeakTypeinfo as usize + 1;
    /// The symbols are in the same TU. These are in the order that they need to be processed, since
    /// the target of an edge can be the source of another edge of an earlier kind
    const SAME_TU: [Self; 5] = [
        Self::Guard,
        Self::KeyFunction,
        Self::Vtt,
        Self::Typeinfo,
        Self::TypeinfoName,
    ];
}

impl SymbolRelationshipGraph {
    /// Build the graph from the symbols and the raw parts of the ELF.
    ///
    /// - `syms`: Symbols to include. Only functions and objects are used.
    /// - `strtab`: String table for the names of `syms`.
    /// - `section_headers`: All section headers, to check which ones are mergeable.
    /// - `dynrelas`: Dynamic relocations, which have the function pointers in the vtables.
    /// - `dynsyms`: Dynamic symbols, which `dynrelas` refers to.
    ///
    /// This runs in the current rayon thread pool. Use `pool.install()` to run it in another one.
    pub fn parse(
        syms: &[elf::Sym],
        strtab: elf::Strtab<'_>,
        section_headers: &[SectionHeader],
        dynrelas: &RelocSection<'_>,
        dynsyms: &Symtab<'_>,
    ) -> Self {
        let name = |i: SymIndex| strtab.get(syms[i as usize].st_name);

        // `(address, symbol)`
        let mut functions: Vec<(u64, SymIndex)> = vec![];
        // ELF section index -> objects
        let mut sections = FxHashMap::<usize, Vec<SymIndex>>::default();
        for (i, sym) in syms.iter().enumerate() {
            match sym.st_type() {
                STT_FUNC => functions.push((sym.st_value, i as SymIndex)),
                STT_OBJECT => sections
                    .entry(sym.st_shndx)
                    .or_default()
                    .push(i as SymIndex),
                _ => {}
            }
        }
        let objects: Vec<SymIndex> = sections.values().flatten().copied().collect();

        // These are independent, and each takes a while
        let ((), (pointers, (names, by_name))) = rayon::join(
            || functions.par_sort_unstable(),
            || {
                rayon::join(
                    || parse_pointers(dynrelas, dynsyms),
                    || {
                        let names: Vec<&str> = objects
                            .par_iter()
                            .with_min_len(512)
                            .map(|&i| name(i))
                            .collect();
                        let by_name = make_unique_name_map(&objects, &names);
                        (names, by_name)
                    },
                )
            },
        );
        let functions_at = |addr: u64| {
            let start = functions.partition_point(|&(x, _)| x < addr);
            functions[start..]
                .iter()
                .take_while(move |x| x.0 == addr)
                .map(|x| x.1)
        };
        let find = |prefix: &str, suffix: &str| {
            by_name
                .get(format!("{prefix}{suffix}").as_str())
                .copied()
                .flatten()
        };

        type Targets = SmallVec<SymIndex, 4>;
        let find_edges = |i: SymIndex, name_i: &str| -> Option<(EdgeKind, Targets)> {
            if let Some(variable) = name_i.strip_prefix("_ZGV") {
                return Some((EdgeKind::Guard, SmallVec::from([find("_Z", variable)?])));
            }
            if let Some(class) = name_i.strip_prefix("_ZTI") {
                let kind = match syms[i as usize].st_bind() {
                    STB_WEAK => EdgeKind::WeakTypeinfo,
                    _ => EdgeKind::Typeinfo,
                };
                return Some((kind, SmallVec::from([find("_ZTV", class)?])));
            }
            if let Some(class) = name_i.strip_prefix("_ZTT") {
                return Some((EdgeKind::Vtt, SmallVec::from([find("_ZTV", class)?])));
            }
            if let Some(class) = name_i.strip_prefix("_ZTS") {
                return Some((
                    EdgeKind::TypeinfoName,
                    SmallVec::from([find("_ZTI", class)?]),
                ));
            }
            let class = name_i.strip_prefix("_ZTV")?;
            let vtable = &syms[i as usize];
            let (start, end) = (vtable.st_value, vtable.st_value + vtable.st_size);
            let first = pointers.partition_point(|&(x, _)| x < start);
            let mut functions = pointers[first..]
                .iter()
                .take_while(|x| x.0 < end)
                .flat_map(|x| functions_at(x.1))
                .filter(|&f| syms[f as usize].st_bind() == vtable.st_bind());
            if vtable.st_bind() == STB_WEAK {
                Some((EdgeKind::WeakVtable, functions.collect()))
            } else {
                let key = functions.find(|&f| is_member_function(name(f), class))?;
                Some((EdgeKind::KeyFunction, SmallVec::from([key])))
            }
        };
        let found: Vec<_> = objects
            .par_iter()
            .zip(&names)
            .with_min_len(256)
            .filter_map(|(&i, name_i)| Some((i, find_edges(i, name_i)?)))
            .collect();
        let mut edges: [Vec<_>; EdgeKind::COUNT] = Default::default();
        for (from, (kind, targets)) in found {
            edges[kind as usize].extend(targets.into_iter().map(|to| (from, to)));
        }

        // strings and constants are deduplicated across TUs in mergeable sections
        let is_mergeable = |section: usize| {
            section_headers
                .get(section)
                .is_none_or(|x| x.sh_flags & SHF_MERGE as u64 != 0)
        };
        let sections = sections
            .into_iter()
            .filter(|(section, _)| !is_mergeable(*section))
            .map(|(_, mut objects)| {
                objects.sort_unstable_by_key(|&i| syms[i as usize].st_value);
                objects
            })
            .collect();

        Self { sections, edges }
    }

    /// Fill in the owners that are [`NO_TU`], if there is only one TU that they can be in based on the
    /// known symbols.
    pub fn infer_owners(&self, owners: &mut [TuIndex]) {
        let sections = self.ordered_sections(owners);
        for kind in EdgeKind::SAME_TU {
            apply_edges(owners, &sections, &self.edges[kind as usize]);
        }
    }

    /// Get the `(first, last)` TU that each symbol without an owner can be in, based on the known
    /// symbols. Symbols without any limit are not included.
    ///
    /// `last_tu` is the index of the last TU in the ELF
    pub fn possible_tus(
        &self,
        owners: &[TuIndex],
        last_tu: TuIndex,
    ) -> FxHashMap<SymIndex, (TuIndex, TuIndex)> {
        let mut out = FxHashMap::default();
        for section in self.ordered_sections(owners) {
            let mut first = 0;
            let mut unknown = vec![];
            for &i in section {
                let owner = owners[i as usize];
                if owner == NO_TU {
                    unknown.push(i);
                } else {
                    out.extend(unknown.drain(..).map(|x| (x, (first, owner))));
                    first = owner;
                }
            }
            out.extend(unknown.drain(..).map(|x| (x, (first, last_tu))));
        }
        for (kind, is_first) in [
            (EdgeKind::WeakVtable, true),
            (EdgeKind::WeakTypeinfo, false),
        ] {
            for &(from, to) in &self.edges[kind as usize] {
                let tu = owners[to as usize];
                if owners[from as usize] != NO_TU || tu == NO_TU {
                    continue;
                }
                let (first, last) = out.entry(from).or_insert((0, last_tu));
                // ignore it if it contradicts the section order
                if *first <= tu && tu <= *last {
                    *(if is_first { first } else { last }) = tu;
                }
            }
        }
        out
    }

    /// Get the weak vtables. Other weak symbols can be narrowed down more after these are known
    pub fn weak_vtables(&self) -> impl Iterator<Item = SymIndex> {
        let edges = &self.edges[EdgeKind::WeakVtable as usize];
        edges.iter().map(|x| x.0)
    }

    /// Get the sections where the known symbols are in link order, which may not be the case with a
    /// custom linker script
    fn ordered_sections(&self, owners: &[TuIndex]) -> Vec<&[SymIndex]> {
        let is_ordered = |section: &&Vec<SymIndex>| {
            let tus = section.iter().map(|&i| owners[i as usize]);
            tus.filter(|&x| x != NO_TU).is_sorted()
        };
        let sections = self.sections.iter().filter(is_ordered);
        sections.map(|x| x.as_slice()).collect()
    }
}

/// For each `(from, to)` edge, put `from` in the same TU as `to` if that is allowed by the section
/// order. Then, match all symbols that can only be in one TU
fn apply_edges(owners: &mut [TuIndex], sections: &[&[SymIndex]], edges: &[(SymIndex, SymIndex)]) {
    let mut candidates = FxHashMap::<SymIndex, TuIndex>::default();
    for &(from, to) in edges {
        let tu = owners[to as usize];
        if owners[from as usize] == NO_TU && tu != NO_TU {
            candidates.insert(from, tu);
        }
    }
    // Two passes: the second one uses the accepted candidates as known symbols
    for candidates in [Some(&candidates), None] {
        for &section in sections {
            let mut rest = section;
            let mut previous = None;
            while !rest.is_empty() {
                // run of unknown symbols between 2 known ones
                let len = rest.iter().position(|&i| owners[i as usize] != NO_TU);
                let (unknown, tail) = rest.split_at(len.unwrap_or(rest.len()));
                let next = tail.first().map(|&i| owners[i as usize]);
                for &i in unknown {
                    let candidate = candidates.and_then(|x| x.get(&i)).copied();
                    let allowed = candidate.filter(|&x| {
                        previous.is_none_or(|previous| previous <= x)
                            && next.is_none_or(|next| x <= next)
                    });
                    if let Some(tu) = previous.filter(|_| previous == next).or(allowed) {
                        owners[i as usize] = tu;
                    }
                }
                previous = next;
                rest = tail.get(1..).unwrap_or_default();
            }
        }
    }
}

/// Map the names to the symbols. It is `None` if there are multiple symbols with the name, which is
/// possible for local symbols
fn make_unique_name_map<'elf>(
    syms: &[SymIndex],
    names: &[&'elf str],
) -> FxHashMap<&'elf str, Option<SymIndex>> {
    let mut map = FxHashMap::with_capacity_and_hasher(syms.len(), Default::default());
    for (&i, &name) in syms.iter().zip(names) {
        map.entry(name).and_modify(|x| *x = None).or_insert(Some(i));
    }
    map
}

/// If the mangled function name is a member of the class (mangled, without the `_Z`)
fn is_member_function(function: &str, class: &str) -> bool {
    let class = match class.strip_prefix('N') {
        Some(x) => x.strip_suffix('E').unwrap_or(x),
        None => class,
    };
    let Some(function) = function.strip_prefix("_ZN") else {
        return false;
    };
    let function = function.strip_prefix('K').unwrap_or(function);
    function.starts_with(class)
}

/// Get the pointers filled in by dynamic relocations, as sorted `(location, target)` addresses
fn parse_pointers(dynrelas: &RelocSection<'_>, dynsyms: &Symtab<'_>) -> Vec<(u64, u64)> {
    let mut pointers: Vec<_> = dynrelas
        .iter()
        .filter_map(|x| {
            let addend = x.r_addend.unwrap_or_default() as u64;
            match x.r_type {
                R_AARCH64_RELATIVE => Some((x.r_offset, addend)),
                R_AARCH64_ABS64 => {
                    let sym = dynsyms.get(x.r_sym)?;
                    Some((x.r_offset, sym.st_value.wrapping_add(addend)))
                }
                _ => None,
            }
        })
        .collect();
    pointers.par_sort_unstable();
    pointers
}
