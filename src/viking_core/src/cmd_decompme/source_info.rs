use std::path::Path;
use std::process::Command;

use clang::{Clang, Entity as ClangEntity, Index as ClangIndex};
use colored::Colorize;
use cu::pre::*;
use json_compilation_db::{Entries as CompDbEntries, Entry as CompDbEntry};
use tempfile::Builder as TempFileBuilder;

use crate::config::Config;
use crate::fl;
use crate::ui;

use crate::cmd_decompme::Args;
use crate::cmd_decompme::context_reducer;

/// Information after discovering and preprocessing the source
#[derive(Default)]
pub struct PreprocessedSource {
    pub source: String,
    pub context: String,
    pub compiler_flags: Option<String>,
}

#[cu::context("failed to prepare source and context")]
pub fn prepare_source_info(
    config: &Config,
    args: &Args,
    source_file: &str,
    function_info: &fl::Info,
) -> cu::Result<PreprocessedSource> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L497
    ui::step!("source file: {}", source_file.dimmed());

    let (entry, source_path) = {
        let compilation_db = load_compilation_database(config, args)?;
        let source_file_abs = Path::new(source_file).normalize_exists()?;
        let mut entry = cu::check!(
            compilation_db
                .into_iter()
                .find(|e| e.file == source_file_abs),
            "compile_commands.json does not contain '{}'",
            source_file_abs.display()
        )?;
        let source_path = source_file_abs.into_utf8()?;

        remove_output_flags(&mut entry.arguments);

        (entry, source_path)
    };

    let mut output_source = format!(
        "// function name: {}\n\
            // original address: {:#x} \n\
            \n",
        function_info.name(),
        function_info.offset,
    );

    let PreprocessorOutput {
        context,
        system_include_dirs,
    } = {
        let mut preprocessor_output = run_preprocessor(&entry)?;
        match extract_function_from_source(&mut preprocessor_output.context, function_info.name()) {
            Ok(function_source) => {
                output_source.push_str(&function_source);
            }
            Err(e) => {
                ui::error!("{e:?}");
                ui::print_warning("Unable to automatically move function to \"Source code\" tab!");
                output_source.push_str(
                    "// the source function was not found when creating this scratch\n\
                    // please manually move it from the \"Context\" tab to the \"Source code\" tab",
                );
            }
        }
        preprocessor_output
    };

    let mut command = entry.arguments;
    // Remove the compiler command name.
    let compiler = command.remove(0);
    let mut sysroot = None;
    let mut prev = "".to_string();
    let mut remove_next = false;
    // Remove the sysroot parameter, include dirs and source file path.
    command.retain(|arg| {
        if remove_next {
            if prev == "--sysroot" {
                sysroot = Some(arg.to_string());
            }
            remove_next = false;
            return false;
        }
        if arg == "--sysroot" || arg == "-I" {
            prev = arg.to_string();
            remove_next = true;
            return false;
        }
        if let Some(p) = arg.strip_prefix("--sysroot=") {
            sysroot = Some(p.to_string());
            return false;
        }
        if arg.starts_with("-I") {
            return false;
        }
        if arg == &source_path {
            return false;
        }
        true
    });
    command.extend(["-x".to_string(), "c++".to_string()]);
    let compiler_flags = Some(command.join(" "));

    let context = context_reducer::reduce(
        config,
        args,
        function_info.name(),
        &compiler,
        entry.directory.as_utf8()?,
        sysroot.as_deref(),
        &command,
        &system_include_dirs,
        &output_source,
        context,
        args.context_reduction_level(),
    )?;

    ui::step!(
        "context: {} ({} lines)",
        ui::ByteFormat(context.len() as u32),
        context.lines().count(),
    );

    Ok(PreprocessedSource {
        source: output_source,
        context,
        compiler_flags,
    })
}

/// Read and parse compile_commands.json
#[cu::context("failed to load compilation database")]
fn load_compilation_database(config: &Config, args: &Args) -> cu::Result<CompDbEntries> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L52
    // Read the whole file at once and parse the JSON manually.
    // json_compilation_db::from_file is terribly slow.
    let data_str = match &args.compilation_database {
        Some(p) => {
            ui::note!("overriding compilation database path from args!");
            let p = Path::new(p);
            if p.is_dir() {
                cu::fs::read_string(p.join("compile_commands.json"))?
            } else {
                cu::fs::read_string(p)?
            }
        }
        None => {
            let mut path = config
                .repo
                .compilation_database_with_version(args.version.as_deref());
            if path.is_dir() {
                path.push("compile_commands.json");
            }
            cu::fs::read_string(path)?
        }
    };
    json::parse::<CompDbEntries>(&data_str)
}

/// Remove -c and -o flags
fn remove_output_flags(command: &mut Vec<String>) {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L173
    let mut remove_next = false;
    command.retain(|arg| {
        if remove_next {
            remove_next = false;
            return false;
        }
        if arg == "-c" {
            return false;
        }
        if arg == "-o" {
            remove_next = true;
            return false;
        }
        true
    });
}

/// Run the preprocessor to get the expanded source file
#[cu::context("failed to run preprocessor for entry: {entry:?}")]
fn run_preprocessor(entry: &CompDbEntry) -> cu::Result<PreprocessorOutput> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L275
    let command = &entry.arguments;

    // if args.real_preprocessor {
    // we really want to do -fdirectives-only but older clang doesn't have
    // it... so right now we have an AI generated preprocessor that does
    // the same.
    let output = Command::new(&command[0])
        .current_dir(&entry.directory)
        .arg("-E")
        .args(&command[1..])
        .arg("-C")
        .arg("-v")
        .output()?;

    // Yes, we're assuming the source code uses UTF-8.
    // No, we don't care about other encodings like SJIS.
    let stdout = String::from_utf8(output.stdout)?;
    let stderr = str::from_utf8(&output.stderr)?;

    if !output.status.success() {
        eprintln!("{stderr}");
        cu::bail!("preprocessor command exited unsuccessfully");
    }

    // Post-process the preprocessed output to make it smaller by un-including
    // system headers (e.g. C and C++ standard library headers).
    let system_include_dirs = get_system_include_paths(stderr);
    // let source = uninclude_includes(stdout, &system_include_dirs);
    Ok(PreprocessorOutput {
        context: stdout,
        system_include_dirs,
    })
    // } else {
    //     preprocessor::preprocess_includes(&command[0], &command[1..], &entry.directory, &entry.file)
    // }
}

#[derive(Debug, Default)]
struct PreprocessorOutput {
    /// The source with user headers inlined and conditionals evaluated
    pub context: String,
    /// System include dirs (`-isystem`, built-in, `-idirafter`) in search order.
    /// Headers in these dirs are kept as `#include`, so these are needed to
    /// parse the output (e.g. with libclang)
    pub system_include_dirs: Vec<String>,
}

fn get_system_include_paths(stderr: &str) -> Vec<String> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L191
    stderr
        .lines()
        .skip_while(|&line| line != "#include <...> search starts here:")
        .take_while(|&line| line != "End of search list.")
        .map(|line| line.split_whitespace().next().unwrap().to_string())
        .filter(|path| Path::new(path).is_dir())
        .collect()
}

// /// Strip unnecessary stuff in the context to reduce the size of the request
// ///
// /// This makes the context around 85~92% of what uncompacted context is.
// fn compact_context(context: &str) -> String {
//     let context = strip_comments(context);
//     let mut out = String::new();
//     for line in context.lines() {
//         // remove whitespaces
//         let line = line.trim();
//         if line.is_empty() || line.starts_with("# ") {
//             continue;
//         }
//         if line.starts_with('#') && !out.ends_with('\n') {
//             out.push('\n');
//         }
//         // if there are quotes in the line it's trickier to process
//         if !line.contains(['\'', '"']) {
//             let mut line_compact = String::new();
//             let mut is_space = true;
//             for c in line.chars() {
//                 if c == ' ' {
//                     if is_space {
//                         continue;
//                     }
//                     is_space = true;
//                 } else {
//                     is_space = false;
//                 }
//                 line_compact.push(c);
//             }
//             let l = line_compact
//                 .replace("if (", "if(")
//                 .replace("for (", "for(")
//                 .replace("while (", "while(")
//                 .replace("do {", "do{")
//                 // cannot do it on the left side because it might combine to
//                 // form other operators
//                 .replace("== ", "==")
//                 .replace("= ", "=")
//                 .replace(" + ", "+")
//                 .replace(" - ", "-")
//                 .replace(" * ", "*")
//                 .replace(" / ", "/")
//                 .replace(" % ", "%")
//                 .replace(" > ", ">")
//                 .replace(" < ", "<")
//                 .replace(" << ", "<<")
//                 .replace(" >> ", ">>")
//                 .replace(" ^ ", "^")
//                 .replace("{ ", "{")
//                 .replace("( ", "(")
//                 .replace("[ ", "[")
//                 // these are not safe to replace because
//                 // C99 requires a space after macro name
//                 // .replace(" {", "{")
//                 // .replace(" (", "(")
//                 // .replace(" [", "[")
//                 .replace(" }", "}")
//                 .replace(" )", ")")
//                 .replace(" ]", "]")
//                 .replace("} ", "}")
//                 .replace(") ", ")")
//                 .replace("] ", "]");
//             out.push_str(&l);
//         } else {
//             out.push_str(line);
//         }
//         // optimize out unnecessary new lines
//         if !line.ends_with([';', '{', '[', '(', ',']) {
//             out.push('\n');
//         }
//     }
//     out
// }

/// Extract a function from the preprocessed source, splitting it to just the function as the
/// source, with the remaining being the context
fn extract_function_from_source(
    expanded_source: &mut String,
    function_name: &str,
) -> cu::Result<String> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L153
    let FunctionTextInfo {
        mut range_start,
        range_end,
        namespace,
    } = find_function_with_libclang(expanded_source, function_name)?;

    // Expand function text range to nearest newline before the function to include comments and/or
    // a template assosiated with the function
    if let Some(index) = expanded_source[..range_start].rfind("\n\n") {
        range_start = index + 2;
    }
    let function_text = &expanded_source[range_start..range_end];
    let function_text = if namespace.is_empty() {
        function_text.to_string()
    } else {
        format!("namespace {namespace} {{\n{function_text}\n}}")
    };
    expanded_source.replace_range(range_start..range_end, "");
    Ok(function_text)
}

#[cu::context("failed to find function '{function_name}' in the expanded source with libclang")]
fn find_function_with_libclang(
    expanded_source: &str,
    function_name: &str,
) -> cu::Result<FunctionTextInfo> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L142
    use std::io::Write;

    // Create temporary file to pass as input to libclang. Must have the ".cpp" extension to be
    // parsed correctly
    let mut temp_preprocessed_file = TempFileBuilder::new().suffix(".cpp").tempfile()?;
    cu::check!(
        write!(temp_preprocessed_file, "{expanded_source}"),
        "failed to write expanded source to temp cpp file"
    )?;

    let clang = match Clang::new() {
        Ok(x) => x,
        Err(e) => cu::bail!("failed to create clang instance: {e}"),
    };
    let index = ClangIndex::new(&clang, false, false);
    // note: passing arguments to libclang seems to cause segfaults/traps at runtime
    // on WSL/Ubuntu/Clang 21 (not repro on Arch Linux with Clang 23)
    let tu = cu::check!(
        index.parser(temp_preprocessed_file.path()).parse(),
        "failed to parse expanded source with libclang"
    )?;
    cu::check!(
        try_find_function_from_ast_entity(tu.get_entity(), function_name),
        "unable to find function in AST"
    )
}

struct FunctionTextInfo {
    range_start: usize,
    range_end: usize,
    namespace: String,
}
fn try_find_function_from_ast_entity<'tu>(
    entity: ClangEntity<'tu>,
    fn_name: &str,
) -> Option<FunctionTextInfo> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L83
    fn get_namespace_string<'tu>(entity: clang::Entity<'tu>) -> String {
        let mut parent = Some(entity);
        let mut namespace = String::new();
        while let Some(p) = parent {
            if p.get_kind() != Namespace {
                break;
            }
            if let Some(name) = p.get_display_name() {
                if !namespace.is_empty() {
                    namespace.insert_str(0, "::");
                }
                namespace.insert_str(0, &name);
            }
            parent = p.get_lexical_parent();
        }
        namespace
    }

    use clang::EntityKind::*;
    for child in entity.get_children() {
        // The enum entry name FunctionDecl is misleading here and it applies to both function
        // declarations and definitions like Method
        if !matches!(
            child.get_kind(),
            Method | FunctionDecl | Constructor | Destructor
        ) {
            let recursion_result = try_find_function_from_ast_entity(child, fn_name);
            if recursion_result.is_some() {
                return recursion_result;
            }
            continue;
        }
        let name = child.get_mangled_name();
        let range = child.get_range();
        if !child.is_definition()
            || range.is_none()
            || name.is_none_or(|name| {
                // On some platfroms libclang mangled symbols have two underscores at the start instead
                // of one
                name.strip_prefix("_").unwrap_or(&name) != fn_name && name != fn_name
            })
        {
            continue;
        }
        let range = range.unwrap();
        let start = range.get_start().get_file_location().offset as usize;
        let end = range.get_end().get_file_location().offset as usize;
        let namespace = get_namespace_string(entity);
        return Some(FunctionTextInfo {
            range_start: start,
            range_end: end,
            namespace,
        });
    }
    None
}
