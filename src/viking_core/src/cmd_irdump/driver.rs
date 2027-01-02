use std::path::Path;
use std::process::Command;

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
            let mut decomp = None;
            let mut file_list = None;
            rayon::scope(|scope| {
                // safety: command is short-lived, please don't build at the same time
                scope.spawn(|_| {
                    decomp = Some(unsafe { elf::load_decomp_elf_mmap(config, version) })
                });
                scope.spawn(|_| file_list = Some(fl::load_file_list(config, version)));
            });
            let decomp = decomp.unwrap()?;
            let file_list = file_list.unwrap()?;

            let (info, sym) = file_list.interactive_select_elf_symbol(
                &function_name,
                config,
                &decomp,
                args.translation_unit.as_deref(),
            )?;
            let function_name = info.name();

            let source_file = match &args.source_file {
                Some(s) => {
                    ui::print_warning("source file specified from the command line");
                    eprintln!(
                        "{}",
                        ui::wrap(ui::SymbolNameFormat::new(function_name).file(s), "")
                    );
                    s.to_string()
                }
                None => {
                    let (file, line) = cu::check!(
                        decomp.get_symbol_source_location(sym),
                        "please manually specify the source file with -s"
                    )?;
                    eprintln!(
                        "{}",
                        ui::wrap(
                            ui::SymbolNameFormat::new(function_name).location(&file, line),
                            ""
                        )
                    );
                    file
                }
            };

            let function_name = if args.full {
                None
            } else {
                Some(function_name.to_string())
            };

            (source_file, function_name)
        }
    };

    let compdb_file = normalize_path_string(args.compdb_file.as_deref().unwrap_or(&source_file))?;
    let source_file = normalize_path_string(&source_file)?;
    let compdb_entry = config::load_compilation_database_entry(config, &compdb_file, version)?;

    let output = run_clang_emit_llvm(
        &source_file,
        &compdb_file,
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
    source_file: &str,
    compdb_file: &str,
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

    let normalized_source_file = Path::new(source_file).normalize()?;
    let normalized_compdb_file = Path::new(compdb_file).normalize()?;

    // arg processing
    {
        let mut found_source = false;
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
            if arg == source_file || arg == compdb_file {
                // replace the source file in the compdb arguments
                // with the actual file to compile
                command.arg(source_file);
                found_source = true;
                continue;
            }
            // in case the path in commands is spelled differently..
            if !arg.starts_with('-') {
                if let Ok(normalized_arg_file) = directory.join(arg).normalize() {
                    if normalized_arg_file == normalized_source_file
                        || normalized_arg_file == normalized_compdb_file
                    {
                        command.arg(source_file);
                        found_source = true;
                        continue;
                    }
                }
            }
            command.arg(arg);
        }
        if !found_source {
            cu::bail!(
                "unexpected: did not find the source file in the arguments in compile_commands.json; rerunning cmake might help."
            );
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

fn normalize_path_string(s: &str) -> cu::Result<String> {
    let path = Path::new(s);
    // do not re-normalize if already absolute, to preserve links
    if path.is_absolute() {
        return Ok(s.to_string());
    }
    path.normalize_exists()?.into_utf8()
}
