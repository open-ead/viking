use std::path::Path;
use std::process::Command;

use colored::Colorize;
use cu::pre::*;

use crate::config::{self, Config};
use crate::elf;
use crate::fl;
use crate::ui;

use crate::cmd_irdump::Args;

/// Entry point for the irdump command
pub fn run(config: &Config, args: Args) -> cu::Result<()> {
    let version = args.version.as_deref();

    let (source_file, function_name_or_full) = match &args.function_name {
        None => {
            let Some(s) = &args.source_file else {
                cu::bail!(
                    "--full and --source SOURCE_FILE must be specified when the function name is omitted"
                );
            };
            if !args.full {
                cu::bail!(
                    "--full and --source SOURCE_FILE must be specified when the function name is omitted"
                );
            }
            (s.to_string(), None)
        }
        Some(function_name) => {
            let decomp_elf = elf::load_decomp_elf(config, version)?;
            let file_list = fl::load_file_list(config, version)?;
            let functions = file_list.info_list();
            let decomp_symtab = decomp_elf.make_symbol_map_by_name()?;

            let filtered_functions = decomp_symtab.filter_functions(functions);
            let function_info = filtered_functions.interactive_fuzzy_select(
                function_name,
                "functions that exist in both the file list and the decomp elf",
            )?;
            let function_name = function_info.name();
            eprintln!("{}", ui::format_symbol_name(function_name).bold());

            let source_file = match &args.source_file {
                Some(s) => s.to_string(),
                None => cu::check!(
                    elf::deduce_source_file_from_debug_info(&decomp_elf, function_name),
                    "please manually specify the source file with -s"
                )?,
            };

            let function_name = if args.full {
                None
            } else {
                Some(function_name.to_string())
            };

            (source_file, function_name)
        }
    };

    let compdb_entry = config::load_compilation_database_entry(
        config.repo.compilation_database_with_version(version),
        source_file,
    )?;

    let output = run_clang_emit_llvm(
        &compdb_entry.arguments,
        &compdb_entry.directory,
        &args,
        function_name_or_full.as_deref(),
    )?;

    match args.output {
        Some(path) => {
            if path == "-" {
                println!("{output}");
            } else if !is_dev_null(&path) {
                cu::fs::write(path, output)?;
            }
        }
        _ => {
            println!("{output}");
        }
    }

    Ok(())
}

#[cu::context("failed to call clang to emit LLVM IR")]
fn run_clang_emit_llvm(
    arguments: &[String],
    directory: &Path,
    cli_args: &Args,
    mangled_function: Option<&str>,
) -> cu::Result<String> {
    let mut arguments_iter = arguments.iter();
    let Some(compiler) = arguments_iter.next() else {
        cu::bail!("compile_commands.json entry has empty command");
    };

    let mut command = Command::new(compiler);
    command.current_dir(directory);

    let mut use_stderr_as_output = false;

    {
        let mut remove_next = false;
        for arg in arguments_iter {
            if remove_next {
                remove_next = false;
                continue;
            }
            if arg == "-c" {
                continue;
            }
            if arg == "-o" {
                remove_next = true;
                continue;
            }
            if arg.starts_with("-o") {
                continue;
            }
            if arg.starts_with("-g") {
                continue;
            }
            command.arg(arg);
        }
    }
    command.args(["-S", "-emit-llvm", "-g0", "-o", "-"]);
    if cli_args.passes {
        command.args(["-mllvm", "-print-after-all"]);
        use_stderr_as_output = true;
    }
    if !cli_args.full
        && let Some(f) = mangled_function
    {
        command.args(["-mllvm", &format!("-filter-print-funcs={f}")]);
    }
    command.args(&cli_args.clang_args);

    cu::debug!("calling compiler with args: {:?}", command.get_args());

    let output = cu::check!(command.output(), "error running compiler: {compiler}")?;
    let stdout = match String::from_utf8(output.stdout) {
        Ok(x) => x,
        Err(e) => {
            ui::print_warning("clang output is not utf-8");
            e.into_utf8_lossy()
        }
    };
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    if !output.status.success() {
        eprintln!("{stderr}");
        cu::bail!("clang exited unsuccessfully");
    }
    if let Some(path) = &cli_args.save_stdout
        && !is_dev_null(path)
    {
        cu::fs::write(path, &stdout)?;
    }
    if let Some(path) = &cli_args.save_stderr
        && !is_dev_null(path)
    {
        cu::fs::write(path, &stderr)?;
    }

    Ok(if use_stderr_as_output { stderr } else { stdout })
}

// best-effort detection if a path is "null"
fn is_dev_null(path: &str) -> bool {
    if path == "/dev/null" {
        return true;
    }
    if cfg!(windows) && path == "NUL" {
        return true;
    }
    let Ok(actual) = Path::new(path).normalize() else {
        return false;
    };
    let Ok(expected) = Path::new("/dev/null").normalize() else {
        return false;
    };
    actual == expected
}
