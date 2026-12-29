use std::fmt::Write;
use std::path::Path;

use colored::Colorize;
use goblin::elf::Sym;
use goblin::elf64::sym::{STT_FILE, STT_NOTYPE, STT_OBJECT};
use itertools::Itertools;

use cu::pre::*;
use rustc_hash::FxHashSet;

use crate::config::Config;
use crate::demangle;
use crate::elf;
use crate::fl;
use crate::ui;

use crate::cmd_listsym::Args;

/// Entry point for the listsym command
pub fn run(config: &Config, args: Args) -> cu::Result<()> {
    let _profiler = ui::profiler!("cmd_listsym:run");
    // this preserves color even when piped, not sure why we want this?
    // but it's always here
    colored::control::set_override(true);

    let version = args.version.as_deref();

    let mut file_list = None;
    let mut decomp = None;
    let mut original = None;
    rayon::scope(|scope| {
        scope.spawn(|_| {
            let _profiler = ui::profiler!("cmd_listsym:load_fl");
            file_list = Some(fl::load_file_list(config, version))
        });
        scope.spawn(|_| {
            let _profiler = ui::profiler!("cmd_listsym:load_decomp_elf");
            // safety: command is short-lived; please don't write to the ELF at the same time
            decomp = Some(unsafe { elf::load_decomp_elf_mmap(config, version) });
        });
        scope.spawn(|_| {
            let _profiler = ui::profiler!("cmd_listsym:load_original_elf");
            original = Some(elf::load_original_elf(config, version));
        });
    });

    let file_list = file_list.unwrap()?;
    let decomp = decomp.unwrap()?;
    let original = original.unwrap()?;
    let known_funcs = file_list.info_list().make_known_function_name_map();
    let root = &config.repo.root_path;

    let mut out = String::new();
    let mut tu_buf = String::new();

    for unit in decomp.units() {
        tu_buf.clear();
        let unit_path = Path::new(&unit.source).try_to_rel_from(root);
        let unit_path = unit_path.to_string_lossy();
        if let Some(filter) = &args.filter_unit {
            if !unit_path.contains(filter) {
                continue;
            }
        }
        let mut count = 0;
        let mut prev_value = 0;
        for sym in &unit.syms {
            // Skip duplicate symbols (e.g. C1 / C2 for ctors in classes that do not use virtual inheritance).
            // Because the C1 symbol is usually emitted first, this means that C1 will be printed but not C2.
            let is_duplicate = sym.st_value != 0 && prev_value == sym.st_value;
            prev_value = sym.st_value;
            if !args.show_merged && is_duplicate {
                continue;
            }
            let is_data = sym.st_type() == STT_OBJECT;
            if !args.show_data && is_data {
                continue;
            }
            if !args.show_generated && !sym.has_source_location() {
                continue;
            }
            let mangled_name = decomp.strtab().get(sym.st_name);
            let demangled_name = demangle::demangle_or_as_is(mangled_name);
            if let Some(filter) = &args.filter {
                if !mangled_name.contains(filter) && !demangled_name.contains(filter) {
                    continue;
                }
            }
            let mut is_decompiled = false;

            let info = known_funcs.get(mangled_name);
            if let Some(info) = info {
                is_decompiled = info.is_decompiled();
            }
            if !args.show_decompiled && is_decompiled {
                continue;
            }
            count += 1;
            let status = if is_data {
                "data ".normal().bold()
            } else if is_decompiled {
                "func ".green().bold()
            } else if info.is_some() {
                "func ".cyan().bold()
            } else {
                "unkn ".yellow().bold()
            };
            let _ = write!(
                tu_buf,
                "{} {} {}",
                status,
                demangled_name,
                format!("({mangled_name})").cyan()
            );
            if args.show_source_location
                && let Some((file, line)) = decomp.get_symbol_source_location(sym)
            {
                let file = Path::new(&file).try_to_rel_from(root);
                let file = format!("{}:{}", file.to_string_lossy(), line);
                let _ = write!(tu_buf, " {}", file.italic().dimmed());
            }
            let _ = writeln!(tu_buf);
        }
        if args.show_translation_unit && count > 0 {
            let _ = writeln!(out, "{}:", unit_path.green());
        }
        out += &tu_buf;
    }

    if args.show_undefined {
        tu_buf.clear();
        let mut count = 0;
        let status = "undef".red().bold();
        for slot in decomp.plt() {
            let name = slot.name;
            // if it's also a library function in the original, skip it
            if original.plt_names().contains_name(name) {
                continue;
            }
            let demangled_name = demangle::demangle_or_as_is(name);
            let _ = writeln!(
                tu_buf,
                "{} {} {}",
                status,
                demangled_name,
                format!("({name})").cyan()
            );
            count += 1;
        }
        if args.show_translation_unit && count > 0 {
            let _ = writeln!(out, "<undefined>:");
        }
        out += &tu_buf;
    }

    // print!("{out}");

    Ok(())
}
