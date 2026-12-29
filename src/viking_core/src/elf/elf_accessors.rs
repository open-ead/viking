use cu::pre::*;
use goblin::elf::program_header::PT_LOAD;
use smallvec::SmallVec;

use crate::elf;

impl<TOwner: elf::StableDeref> elf::ElfInfo<TOwner> {
    pub fn get_symbols_by_name(&self, name: &str) -> SmallVec<&elf::Sym, 1> {
        self.sym_names()
            .get(name)
            .iter()
            .map(|i| &self.syms()[*i as usize])
            .collect()
    }
    pub fn get_symbol_source_file(&self, sym: &elf::Sym) -> Option<String> {
        Some(self.get_symbol_source_location(sym)?.0)
    }
    pub fn get_symbol_source_location(&self, sym: &elf::Sym) -> Option<(String, u32)> {
        let unit = self.get_symbol_translation_unit(sym)?;
        let (file, line) = sym.loc?;
        let file = &unit.files[file as usize];
        let file = cu::path!(&(&unit.comp_dir) / (file.dir) / file.name);
        let file = file
            .into_utf8()
            .expect("joining utf-8 strings should be utf-8");
        Some((file, line))
    }
    pub fn get_symbol_translation_unit(&self, sym: &elf::Sym) -> Option<&elf::TranslationUnit<'_>> {
        let unit = sym.unit?;
        Some(&self.units()[unit as usize])
    }

    /// Get the bytes of a virtual memory segment contained within the ELF
    pub fn get_vm_bytes(&self, vm_addr: u32, size: u32) -> cu::Result<elf::VBytes<'_>> {
        let offset = self.get_offset_in_file(vm_addr)?;
        let bytes = &self.bytes()[offset..(offset + size as usize)];
        Ok(elf::VBytes {
            bytes,
            addr: vm_addr,
        })
    }

    /// Get the offset in the ELF file of a virtual memory address
    pub fn get_offset_in_file(&self, vm_addr: u32) -> cu::Result<usize> {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/elf.rs#L338
        let addr = vm_addr as usize;
        for segment in self.program_headers() {
            if segment.p_type != PT_LOAD {
                continue;
            }

            if segment.vm_range().contains(&addr) {
                return Ok(segment.file_range().start + addr - segment.vm_range().start);
            }
        }
        cu::bail!("{:#x} doesn't belong to any load segment", addr)
    }

    /// Deduplicate symbols by address. If multiple symbols are at the same address,
    /// the one with a name lower in alphabetical order is kept.
    pub fn dedupe_symbols<Z: AsRef<goblin::elf::Sym>>(&self, syms: &mut Vec<Z>) {
        let strtab = self.strtab();
        syms.sort_unstable_by_key(|z| elf::Sym::inner_key(z.as_ref(), strtab));
        let mut prev: Option<u64> = None;
        syms.retain(|z| {
            let z = z.as_ref();
            let keep = match prev {
                None => true,
                Some(prev) => z.st_value != prev,
            };
            prev = Some(z.st_value);
            keep
        });
    }
}
