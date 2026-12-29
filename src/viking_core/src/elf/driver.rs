use crate::config::Config;
use crate::elf;

/// Load the optionally-versioned decomp ELF, whose location is defined in the config
///
/// This also loads information about translation units.
///
/// This function is safe. The decomp ELF is usually big which you can load it faster
/// by using the unsafe version `load_decomp_elf_mmap`.
#[cu::context("failed to load decomp elf")]
pub fn load_decomp_elf(config: &Config, version: Option<&str>) -> cu::Result<elf::ElfInfoInMemory> {
    let path = config.repo.decomp_elf_with_version(version);
    let compdb_path = config.repo.compilation_database_with_version(version);
    elf::ElfInfo::load(
        &path,
        elf::ElfLoadOptions {
            address_base: 0,
            tu_options: Some(elf::ElfLoadByUnitsOptions {
                compdb_path: &compdb_path,
            }),
        },
    )
}

/// Load the optionally-versioned decomp ELF, whose location is defined in the config
///
/// This also loads information about translation units.
///
/// # Safety
/// The ELF file is mmap-ed. It must not be written to for the lifetime of the returned `ElfInfo`
/// object. Use `load_decomp_elf` as a safe alternative which loads the file into memory instead.
#[cu::context("failed to load decomp elf with mmap")]
pub unsafe fn load_decomp_elf_mmap(
    config: &Config,
    version: Option<&str>,
) -> cu::Result<elf::ElfInfoMmap> {
    let path = config.repo.decomp_elf_with_version(version);
    let compdb_path = config.repo.compilation_database_with_version(version);
    // safety: caller should ensure the ELF file is not truncated
    unsafe {
        elf::ElfInfo::load_mmap(
            &path,
            elf::ElfLoadOptions {
                address_base: 0,
                tu_options: Some(elf::ElfLoadByUnitsOptions {
                    compdb_path: &compdb_path,
                }),
            },
        )
    }
}

/// Load the optionally-versioned original ELF, whose location is defined in the config
///
/// This does not load information about translation units
#[cu::context("failed to load original elf")]
pub fn load_original_elf(
    config: &Config,
    version: Option<&str>,
) -> cu::Result<elf::ElfInfoInMemory> {
    let path = config.repo.original_elf_with_version(version);
    elf::ElfInfo::load(
        &path,
        elf::ElfLoadOptions {
            address_base: config.repo.address_base,
            tu_options: None,
        },
    )
}
