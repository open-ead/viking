use std::path::Path;

use colored::Colorize;
use cu::pre::*;

use crate::config::{Config, ConfigDecompMeTarget};
use crate::demangle;
use crate::elf;
use crate::fl;
use crate::ui;

use crate::cmd_decompme::Args;
use crate::cmd_decompme::disassembly;
use crate::cmd_decompme::source_info::{self, PreprocessedSource};
use crate::cmd_decompme::upload_scratch::{self, ScratchSource};

/// Entry point for the decompme command
pub fn run(config: &Config, args: Args) -> cu::Result<()> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L456
    let decomp_me_config = cu::check!(
        config.decomp_me.as_ref(),
        "the [decomp_me] config section is required to use this tool"
    )?;
    let version = args.version.as_deref();

    let mut decomp = None;
    let mut file_list = None;
    rayon::scope(|scope| {
        // safety: command is short-lived, please don't build at the same time
        scope.spawn(|_| decomp = Some(unsafe { elf::load_decomp_elf_mmap(config, version) }));
        scope.spawn(|_| file_list = Some(fl::load_file_list(config, version)));
    });
    let decomp = decomp.unwrap()?;
    let file_list = file_list.unwrap()?;
    let (info, sym) = file_list.interactive_select_elf_symbol(
        &args.function_name,
        config,
        &decomp,
        args.translation_unit.as_deref(),
    )?;
    let demangled_name = cu::check!(
        demangle::demangle_str(info.name()),
        "a mangled name is required for decompme"
    )?;

    // eprintln!("{}", ui::format_symbol_name(info.name()).bold());

    let original = elf::load_original_elf(config, version)?;
    let function = original.get_vm_bytes(info.offset, info.size)?;

    let target_asm = disassembly::create_disassembly(&info, &function)?;
    if let Some(path) = &args.export_target {
        cu::debug!("exporting target disassembly to: {path}");
        cu::fs::write(path, &target_asm)?;
        ui::note!("target disassembly exported to {path}");
    }

    let source_info = create_source_info(config, &args, &decomp, &info, sym)?;
    if let Some(path) = &args.export_source {
        cu::debug!("exporting source code to: {path}");
        cu::fs::write(path, &source_info.source)?;
        ui::note!("source code exported to {path}");
    }
    if let Some(path) = &args.export_context {
        cu::debug!("exporting context to: {path}");
        cu::fs::write(path, &source_info.context)?;
        ui::note!("context exported to {path}");
    }
    if let Some(path) = &args.export_compiler_flags {
        cu::debug!("exporting compiler flags to: {path}");
        match &source_info.compiler_flags {
            None => {
                ui::warn!(
                    "compiler flags not found in compile_commands.json, not exporting compiler flags"
                );
            }
            Some(flags) => {
                cu::fs::write(path, flags)?;
                ui::note!("compiler flags exported to {path}");
            }
        }
    }

    if let Some(flags_str) = &source_info.compiler_flags {
        ui::step!(
            "processed compile flags: {}",
            flags_str.as_str().clear().dimmed()
        );
    }
    if let ConfigDecompMeTarget::Preset { preset_id } = &decomp_me_config.target {
        ui::step!("using preset id: {preset_id}");
    }
    ui::step!("using offset: {:#x}", info.offset);

    if args.dry_run {
        println!("not uploading because of --dry-run");
        return Ok(());
    }

    let diff_flags = vec![format!("--adjust-vma={:#x}", info.offset)];

    let source = ScratchSource {
        name: demangled_name.clone(),
        target_asm,
        source_code: source_info.source,
        context: source_info.context,
        diff_label: info.name().to_string(),
        diff_flags,
        compiler_flags: source_info.compiler_flags,
    };
    let urls = upload_scratch::run_upload(decomp_me_config, &args, source)?;

    println!(
        "{}\n\n\
        Claim: {}\n\
        Direct: {}",
        "scratch created successfully!".bold(),
        urls.claim_url,
        urls.base_url
    );

    Ok(())
}

fn create_source_info(
    config: &Config,
    args: &Args,
    decomp: &elf::ElfInfoMmap,
    info: &fl::Info,
    sym: &elf::Sym,
) -> cu::Result<PreprocessedSource> {
    let source_file = match &args.source_file {
        Some(s) => {
            ui::note!("source file is specified, skipping automatic source deduction");
            let path = Path::new(s);
            // normalize the source file path to match in compile_commands.json
            Some(if path.is_absolute() {
                // do not re-normalize if already absolute, to preserve links
                s.to_string()
            } else {
                path.normalize_exists()?.into_utf8()?
            })
        }
        None => match decomp.get_symbol_source_file(sym) {
            None => {
                ui::warn!("failed to deduce source file!");
                None
            }
            Some(x) => Some(x),
        },
    };
    let source_info = match source_file {
        None => None,
        Some(source_file) => {
            let info = source_info::prepare_source_info(config, args, &source_file, info);
            match info {
                Err(e) => {
                    ui::warn!("{e:?}");
                    None
                }
                Ok(x) => Some(x),
            }
        }
    };
    todo!()

    // let source_info = match source_info {
    //     Some(x) => x,
    //     None => {
    //         println!();
    //         if args.source_file.is_some() {
    //             ui::warn!(
    //                 "failed to get the context from the source file specified in args - is that the correct cpp file?\n",
    //             );
    //         } else {
    //             ui::note!(
    //                 "failed to get the context from the inferred source file, consider passing -s [.cpp source] to manually specify a source file.\n",
    //             );
    //         }
    //         // Without the source context, the context needs to be manually
    //         // filled once uploaded. Confirm if that's what the user wants
    //         ui::confirm(
    //             "Continue without source/context?",
    //             false,
    //             Some(
    //                 "You will have to manually run the preprocessor and fill in the source/context on decomp.me",
    //             ),
    //         )?;
    //         // empty source/context info
    //         Default::default()
    //     }
    // };
    // Ok(source_info)
}
