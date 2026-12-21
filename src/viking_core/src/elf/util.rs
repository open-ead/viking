use goblin::container;
use goblin::elf::sym::{STT_COMMON, STT_FUNC, STT_NOTYPE, STT_OBJECT, STT_TLS};
use goblin::elf::{SectionHeader, Sym};

use crate::elf;

#[inline]
pub fn make_goblin_ctx() -> container::Ctx {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L54
    // 64-bit, little endian
    container::Ctx::new(container::Container::Big, container::Endian::Little)
}

pub fn is_symbol_useful(sym: &Sym) -> bool {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L176
    matches!(sym.st_type(), STT_OBJECT | STT_FUNC | STT_COMMON | STT_TLS)
}

#[inline]
pub fn is_in_section(section: &SectionHeader, addr: u64, size: u64) -> bool {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L271
    let begin = section.sh_addr;
    let end = begin + section.sh_size;
    (begin..end).contains(&addr) && (begin..=end).contains(&(addr + size))
}

#[inline]
pub fn is_undefined_sym(sym: &Sym) -> bool {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L184
    sym.st_type() == STT_NOTYPE && sym.st_value == 0
}

/// Returns a path to the source file where the specified function is defined.
///
/// This is a convenience wrapper for [`create_addr2line_ctx`](elf::OwnedElf::create_addr2line_ctx)
/// and [`find_file_and_line_by_symbol`](elf::OwnedElf::find_file_and_line_by_symbol).
/// If getting the file for more than one symbol, call the underlying functions directly
/// to reuse the addr2line context.
#[cu::context("failed to deduce source file for function '{function_name}' from debug info")]
pub fn deduce_source_file_from_debug_info(
    decomp_elf: &elf::OwnedElf,
    function_name: &str,
) -> cu::Result<String> {
    let ctx = decomp_elf.create_addr2line_ctx()?;
    let (file, _) = decomp_elf.find_file_and_line_by_symbol(&ctx, function_name)?;

    Ok(file)
}
