use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::time::Instant;

use colored::Colorize;
use itertools::Itertools;
use tempfile::Builder as TempFileBuilder;

use crate::config::Config;
use crate::ui;

use crate::cmd_decompme::slop;
use crate::cmd_decompme::{Args, ContextReductionLevel};

#[cu::context("failed to reduce context")]
#[allow(clippy::too_many_arguments)]
pub fn reduce<'a>(
    config: &Config,
    args: &Args,
    function_label: &str,
    compiler: &str,
    directory: &str,
    sysroot: Option<&str>,
    compiler_flags: &[String],
    system_include_paths: &[String],
    context: String,
    level: ContextReductionLevel,
) -> cu::Result<String> {
    if level == ContextReductionLevel::NoReduction {
        cu::debug!("context reduction is disabled, skipping");
        return Ok(context);
    }

    let mut metrics = Metrics::new(&context);
    let mut known_good_context = context.clone();

    let pass = "process preprocessed includes";
    let (context, source) = process_include_stack(&context, system_include_paths)?;
    metrics.update(&context);
    metrics.print(pass);

    let pass = "strip comments";
    let previous_context = context;
    let context = slop::strip_comments(&previous_context);
    metrics.update(&context);
    metrics.print(pass);

    let pass = "remove useless lines";
    let previous_context = context;
    let context = remove_useless_lines(&previous_context);
    metrics.update(&context);
    metrics.print(pass);

    fn combine_context_and_source(mut c: String, s: &str) -> String {
        c.push('\n');
        c.push_str(s);
        c
    }

    if args.export_current.is_none() {
        // skip the compilation below, which takes a few seconds
        if level <= ContextReductionLevel::Fast {
            return Ok(combine_context_and_source(context, &source));
        }
    }

    ui::print_step("compiling current context...");

    // the output disassembly is needed for further reduction to compare
    // the output after removing a chunk of code
    let llvm_objdump = config.repo.find_tool("llvm-objdump")?;
    let compile_args = RunCompilerArgs {
        llvm_objdump,
        function_label: function_label.to_string(),
        compiler: compiler.to_string(),
        directory: directory.to_string(),
        sysroot: sysroot.map(|x| x.to_string()),
        compiler_flags: compiler_flags.to_vec(),
    };
    let current = cu::check!(
        run_compiler(&compile_args, &source, &context, true),
        "failed to compile context"
    )?;
    let current = cu::check!(current, "failed to get current disassembly")?;
    if let Some(path) = &args.export_current {
        cu::debug!("exporting current disassembly to: {path}");
        cu::fs::write(path, &current.disassembly)?;
        ui::note!("current disassembly exported to {path}");
    }

    if level <= ContextReductionLevel::Fast {
        return Ok(combine_context_and_source(context, &source));
    }

    ui::print_step("reducing context...");

    macro_rules! check_disassemly {
        ($pass:ident, $known_good_context:ident, $context:ident) => {
            let next = cu::check!(
                run_compiler(
                    &compile_args,
                    &source,
                    &$context,
                    true
                ),
                "failed to compile after reduction pass: {}", $pass
            )?;
            let Some(next) = next else {
                ui::error!(
                    "unexpected: failed to compile after reduction pass: {}; please report this bug", $pass
                );
                return Ok($known_good_context);
            };
            if &next.disassembly != &current.disassembly {
                ui::error!(
                    "unexpected: disassembly changed after reduction pass: {}; please report this bug", $pass
                );
                return Ok($known_good_context);
            }
            #[allow(unused)]
            {
                $known_good_context = $context.clone();
            }
        }
    }

    // note: the target size assumes no indentation, so the
    // final size will be ~10% larger

    // compute the source size so we lower the context target size accordingly
    let source_size = source.len();

    let pass = "large-window reduction";
    let previous_context = context;
    let tree = slop::LexicalTree::new(&previous_context);
    let context = cu::check!(
        run_lexical_reduction(
            pass,
            &compile_args,
            &current,
            &source,
            tree,
            1,
            2_000_000usize.saturating_sub(source_size), // ~ 2.0MB
        ),
        "failed to reduce context: pass {pass}"
    )?;
    metrics.update(&context);
    metrics.print(pass);
    check_disassemly!(pass, known_good_context, context);

    if level <= ContextReductionLevel::LargeWindow {
        return Ok(combine_context_and_source(context, &source));
    }

    let pass = "small-window reduction";
    let previous_context = context;
    let tree = slop::LexicalTree::new(&previous_context);
    let context = cu::check!(
        run_lexical_reduction(
            pass,
            &compile_args,
            &current,
            &source,
            tree,
            2,
            1_200_000usize.saturating_sub(source_size)
        ),
        "failed to reduce context: pass {pass}"
    )?;
    metrics.update(&context);
    metrics.print(pass);
    check_disassemly!(pass, known_good_context, context);

    if level <= ContextReductionLevel::SmallWindow {
        return Ok(combine_context_and_source(context, &source));
    }

    let pass = "max reduction";
    let previous_context = context;
    let tree = slop::LexicalTree::new(&previous_context);
    let context = cu::check!(
        run_lexical_reduction(
            pass,
            &compile_args,
            &current,
            &source,
            tree,
            4,
            80_000usize.saturating_sub(source_size)
        ),
        "failed to reduce context: pass {pass}"
    )?;
    metrics.update(&context);
    metrics.print(pass);
    check_disassemly!(pass, known_good_context, context);

    Ok(combine_context_and_source(context, &source))
}

struct Metrics {
    original_bytes: u32,
    original_lines: u32,
    previous_bytes: u32,
    previous_lines: u32,
    current_bytes: u32,
    current_lines: u32,
}
impl Metrics {
    fn new(code: &str) -> Self {
        let bytes = code.len() as u32;
        let lines = code.lines().count() as u32;
        Self {
            original_bytes: bytes,
            original_lines: lines,
            previous_bytes: bytes,
            previous_lines: lines,
            current_bytes: bytes,
            current_lines: lines,
        }
    }
    fn update(&mut self, code: &str) {
        self.previous_bytes = self.current_bytes;
        self.previous_lines = self.current_lines;
        self.current_bytes = code.len() as u32;
        self.current_lines = code.lines().count() as u32;
    }
    fn print(&self, pass_name: &str) {
        cu::debug!(
            "context reduction pass: {pass_name}\n\
        - current = {}, {} lines\n\
        - compared to previous = {} ({}), {} lines ({})\n\
        - compared to original = {} ({}), {} lines ({})",
            ui::ByteFormat(self.current_bytes),
            self.current_lines,
            ui::ByteFormat(self.previous_bytes),
            ui::Percent(self.current_bytes, self.previous_bytes),
            self.previous_lines,
            ui::Percent(self.current_lines, self.previous_lines),
            ui::ByteFormat(self.original_bytes),
            ui::Percent(self.current_bytes, self.original_bytes),
            self.original_lines,
            ui::Percent(self.current_lines, self.original_lines),
        );
    }
}

/// Use the include metadata in the preprocessor output (i.e. lines that start with '# ')
/// to optimize includes:
///
/// - Uninclude includes that are from one of the include_paths.
/// - Split the last region of code that is not in any includes, which is likely
///   going to contain the function in question. This section can then be skipped
///   while optimizing the rest.
///
/// Returns (processed_context, last_region)
#[cu::context("error walking the include stack of the preprocessor output")]
fn process_include_stack(code: &str, uninclude_paths: &[String]) -> cu::Result<(String, String)> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L201
    let mut result = String::with_capacity(code.len());

    // The current include stack.
    struct Include<'a> {
        file: &'a str,
        is_system_header: bool,
    }
    let mut include_stack: Vec<Include> = Vec::new();
    // start of the last region in result that is not in any includes
    let mut last_region_start = 0;

    let is_including_system_header = |include_stack: &Vec<Include>| {
        if let Some(include) = include_stack.last() {
            include.is_system_header
        } else {
            false
        }
    };

    for line in code.lines() {
        if line.starts_with("# ") {
            let split: Vec<_> = line.split(' ').collect();
            if split.len() >= 4 {
                // [#, lineno, "/path/to/source.cpp", 1, 3]
                let file = split[2].trim_matches('"');
                let flags = &split[3..];
                let is_system_header = flags.contains(&"3");

                let was_including_system_header = is_including_system_header(&include_stack);

                if flags.contains(&"1") {
                    // Start of a new file.
                    include_stack.push(Include {
                        file,
                        is_system_header,
                    });

                    if is_system_header && !was_including_system_header {
                        for path in uninclude_paths {
                            if let Some(relative_include) = file.strip_prefix(path) {
                                result
                                    .push_str(&format!("#include <{}>\n", &relative_include[1..]));
                                last_region_start = result.len();
                                break;
                            }
                        }
                    }
                } else if flags.contains(&"2") {
                    // End of an included file.
                    let popped = include_stack.pop();
                    cu::ensure!(popped.is_some(), "cannot pop empty include stack")?;

                    if let Some(current_include) = include_stack.last() {
                        cu::ensure!(current_include.file == file)?;
                    }

                    // Skip the '# ... 2' line as the corresponding '# ... 1' was not emitted.
                    if was_including_system_header {
                        continue;
                    }
                }
            }
        }

        // Skip lines that come from a system header, as those have been replaced with an #include.
        if is_including_system_header(&include_stack) {
            continue;
        }

        result.push_str(line);
        result.push('\n');
        if !include_stack.is_empty() {
            last_region_start = result.len();
        }
    }

    // the line markers (for example, `# 12 "foo.cpp" 2` when returning from an include) are
    // removed here since the last region is not processed by the other passes
    let last_region = result
        .split_off(last_region_start)
        .lines()
        .filter(|line| !line.starts_with("# "))
        .fold(String::new(), |mut out, line| {
            out.push_str(line);
            out.push('\n');
            out
        });

    Ok((result, last_region))
}

fn remove_useless_lines(context: &str) -> String {
    let mut out = String::with_capacity(context.len());
    for line in context.lines() {
        let line = line.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with("# ") {
            continue;
        }
        // preserve indent
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn run_lexical_reduction(
    pass_name: &str,
    compile_args: &RunCompilerArgs,
    expected: &CompilerTestOutput,
    source: &str,
    mut tree: slop::LexicalTree,
    max_iterations_per_window: usize,
    target_size: usize,
) -> cu::Result<String> {
    let start = Instant::now();
    let num_threads = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4);
    let mut window = (tree.len() / num_threads).max(1);
    let mut message_buf = Vec::with_capacity(num_threads);
    let mut removable = Vec::with_capacity(num_threads);
    let mut removable_ok_buf = Vec::with_capacity(num_threads);

    let mut cur_window_iterations = 0;
    'outer: while window > 64 {
        let mut did_remove = false;
        let mut cur_end = usize::MAX;
        while cur_end > 0 {
            let tree_len = tree.len();
            let tree_len_upper = tree.len_upperbound(0);
            if tree_len_upper < target_size {
                break 'outer;
            }
            cur_end = cur_end.min(tree_len);
            {
                let mut stderr = std::io::stderr().lock();
                if window * (num_threads + 1) >= tree_len {
                    let _ = write!(
                        stderr,
                        "\r\x1b[2K[{} using {} threads] window: {}, {}",
                        pass_name.bright_cyan(),
                        num_threads,
                        ui::ByteFormat(window as u32),
                        ui::ByteFormat(tree_len as u32)
                    );
                } else {
                    let _ = write!(
                        stderr,
                        "\r\x1b[2K[{} using {} threads] window: {}, {}, {}",
                        pass_name.bright_cyan(),
                        num_threads,
                        ui::ByteFormat(window as u32),
                        ui::Percent((tree_len - cur_end) as u32, tree_len as u32),
                        ui::ByteFormat(tree_len as u32)
                    );
                }
                let _ = stderr.flush();
            }

            // test and collect ranges that can be removed individually
            let (send, recv) = mpsc::channel();
            rayon::scope(|s| {
                let mut end = cur_end;
                for _ in 0..num_threads {
                    let (start, real_end) = tree.span(end.saturating_sub(window), end);
                    if start >= real_end {
                        break;
                    }
                    let tree = &tree;
                    let send = &send;
                    s.spawn(move |_| {
                        let mut test_code = String::with_capacity(tree_len_upper);
                        // for testing we do not need have indentation
                        tree.fill_code_with_spans_removed(&mut test_code, &[(start, real_end)], 0);
                        let out = run_compiler(compile_args, source, &test_code, false);
                        let _ = send.send((start, real_end, out));
                    });
                    end = start;
                }
            });
            message_buf.clear();
            drop(send);
            message_buf.extend(recv);
            message_buf.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
            removable.clear();
            for (start, end, temp_disassembly) in message_buf.drain(..) {
                // update starting position for next iteration
                cur_end = start;
                if let Some(x) = temp_disassembly?
                    && &x == expected
                {
                    removable.push((start, end))
                }
            }
            if removable.len() > 1 {
                // if more than 1 removable, need to test how many can be removed together
                let (send, recv) = mpsc::channel();
                rayon::scope(|s| {
                    // test removing 0..=i together
                    for i in 1..removable.len() {
                        let send = &send;
                        let tree = &tree;
                        let removable = &removable;
                        s.spawn(move |_| {
                            let mut test_code = String::with_capacity(tree_len_upper);
                            tree.fill_code_with_spans_removed(&mut test_code, &removable[0..=i], 0);
                            let out = run_compiler(compile_args, source, &test_code, false);
                            let _ = send.send((i, out));
                        });
                    }
                });
                removable_ok_buf.clear();
                removable_ok_buf.extend(std::iter::repeat_n(false, removable.len()));
                drop(send);
                for (i, temp_disassembly) in recv {
                    if let Some(x) = temp_disassembly?
                        && &x == expected
                    {
                        // 0..=i is removable
                        removable_ok_buf[i] = true;
                    }
                }
                let keep = 1 + removable_ok_buf[1..].iter().take_while(|x| **x).count();
                if keep < removable.len() {
                    cur_end = removable[keep].1;
                    removable.truncate(keep);
                }
            }
            for (start, end) in removable.iter().copied() {
                tree.remove(start, end);
                did_remove = true;
            }
        }
        cur_window_iterations += 1;
        let mut shrink_window = !did_remove;
        if !shrink_window && cur_window_iterations >= max_iterations_per_window {
            shrink_window = true;
        }
        if shrink_window {
            cur_window_iterations = 0;
            window /= 2;
        }
    }
    let output = tree.code(4);
    {
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(
            stderr,
            "\r\x1b[2K[{}] done in {:.02}s, {}",
            pass_name.bright_cyan(),
            start.elapsed().as_secs_f32(),
            ui::ByteFormat(output.len() as u32),
        );
        let _ = stderr.flush();
    }

    Ok(output)
}

#[derive(Clone)]
struct RunCompilerArgs {
    llvm_objdump: PathBuf,
    function_label: String,
    compiler: String,
    directory: String,
    sysroot: Option<String>,
    compiler_flags: Vec<String>,
}

#[derive(PartialEq)]
struct CompilerTestOutput {
    // for the output to be considered "the same", it must have
    // the exact same disassembly for the target function.
    // We also check the number of warnings to avoid generating
    // more warnings by removing implementations
    disassembly: String,
    num_warnings: u32,
}

/// Run the compiler and get the disassembly
#[cu::context("failed to run compiler on the reduced context")]
fn run_compiler(
    compile_args: &RunCompilerArgs,
    source: &str,
    context: &str,
    print_error: bool,
) -> cu::Result<Option<CompilerTestOutput>> {
    let mut temp_source_file = cu::check!(
        TempFileBuilder::new().suffix(".cpp").tempfile(),
        "fail to create temp source file for test compiling reduced context"
    )?;
    let temp_object_file = cu::check!(
        TempFileBuilder::new().suffix(".o").tempfile(),
        "fail to create temp object file for test compiling reduced context"
    )?;

    cu::check!(
        write!(temp_source_file, "{context}\n{source}"),
        "failed to write reduced context and source to temp cpp file"
    )?;

    let mut command = Command::new(&compile_args.compiler);
    command.current_dir(&compile_args.directory);
    if let Some(sysroot) = &compile_args.sysroot {
        command.arg("--sysroot").arg(sysroot);
    }
    command.args(&compile_args.compiler_flags);
    // turn off color so warnings below aren't missed
    command.arg("-fdiagnostics-color=never");
    // allow removal of code that introduce unused-* warnings
    command.arg("-Wno-unused");
    command.arg("-c");
    command.arg("-o");
    command.arg(temp_object_file.path());
    command.arg(temp_source_file.path());

    let output = cu::check!(command.output(), "failed to spawn the compiler process")?;
    if !output.status.success() {
        if print_error {
            ui::error!(
                "compile failed: {}",
                String::from_utf8_lossy_owned(output.stderr)
            );
        }
        return Ok(None);
    }

    let stderr = String::from_utf8_lossy_owned(output.stderr);
    let mut num_warnings = 0;
    for line in stderr.lines() {
        if line.contains(": warning:") {
            num_warnings += 1;
        }
    }

    // find the address of the function in interest
    let output = cu::check!(
        Command::new(&compile_args.llvm_objdump)
            .arg("-t")
            .arg(temp_object_file.path())
            .output(),
        "failed to spawn llvm-objdump to dump symbols"
    )?;
    if !output.status.success() {
        if print_error {
            ui::error!(
                "llvm-objdump failed to get symbols: {}",
                String::from_utf8_lossy_owned(output.stderr)
            );
        }
        // this is a hard failure since just dumping the symbols shouldn't fail
        cu::bail!("llvm-objdump failed to get symbols");
    }

    // parse the output
    let output = String::from_utf8(output.stdout)?;
    let mut address = None;
    for line in output
        .lines()
        .skip_while(|x| !x.starts_with("SYMBOL TABLE:"))
        .skip(1)
    {
        let line = line.trim();
        let Some(i) = line.rfind(' ') else {
            continue;
        };
        let symbol = line[i + 1..].trim();
        if symbol != compile_args.function_label {
            continue;
        }
        let Some(i) = line.find(' ') else {
            continue;
        };
        let address_str = line[..i].trim().trim_start_matches('0');
        let address_numeric = if address_str.is_empty() {
            0
        } else {
            cu::check!(
                u32::from_str_radix(address_str, 16),
                "failed to parse symbol address: {address_str}"
            )?
        };
        address = Some(address_numeric);
        break;
    }

    let Some(address) = address else {
        if print_error {
            ui::error!("did not find the function in the object");
        }
        // not a hard error since the reduction pass could cause the target function
        // to disappear from the object
        return Ok(None);
    };

    // using adjust_vma to put the function always at the same address when dumping,
    // so the output is consistent
    let adjust_vma = cu::check!(0x7000000u32.checked_sub(address), "{address} is too large")?;

    let output = cu::check!(
        Command::new(&compile_args.llvm_objdump)
            .arg(format!(
                "--disassemble-symbols={}",
                compile_args.function_label
            ))
            .args([
                "--no-debuginfod",
                "--no-show-raw-insn",
                "--no-leading-addr",
                // since the object is not a complete linked object, show
                // the relocation info to be more consistent
                "--reloc",
            ])
            .arg(format!("--adjust-vma={adjust_vma}"))
            .arg(temp_object_file.path())
            .output(),
        "failed to disassemble target function with llvm-objdump"
    )?;
    if !output.status.success() {
        if print_error {
            ui::error!(
                "llvm-objdump failed to disassemble the target function: {}",
                String::from_utf8_lossy_owned(output.stderr)
            );
        }
        // this is a hard failure since just dumping the symbols shouldn't fail
        cu::bail!("llvm-objdump failed to disassemble the target function");
    }

    let output = String::from_utf8(output.stdout)?;
    let disassembly = output
        .lines()
        .skip_while(|x| !x.starts_with("Disassembly of section"))
        .skip(1)
        .map(|x| x.trim())
        .join("\n");

    Ok(Some(CompilerTestOutput {
        disassembly,
        num_warnings,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_process_include_stack() {
        let code = r#"# 1 "src/Foo.cpp"
# 1 "<built-in>" 1
# 1 "<built-in>" 3
# 400 "<built-in>" 3
# 1 "<command line>" 1
# 1 "<built-in>" 2
# 1 "src/Foo.cpp" 2
# 1 "include/Foo.h" 1
struct Foo { int x; };
# 1 "/sys/include/stdint.h" 1 3
typedef int int32_t;
# 2 "include/Foo.h" 2
int foo_h();
# 2 "src/Foo.cpp" 2
int a;
# 1 "/sys/include/string.h" 1 3
void* memcpy();
# 3 "src/Foo.cpp" 2

# 10 "src/Foo.cpp"
int Foo::get() { return x; }
"#;
        let (context, last_region) =
            process_include_stack(code, &["/sys/include".to_string()]).unwrap();
        assert_eq!(
            last_region, "\nint Foo::get() { return x; }\n",
            "the last region does not include the system header or line markers"
        );
        assert!(context.contains("struct Foo { int x; };\n"));
        assert!(context.contains("#include <stdint.h>\n"));
        assert!(context.contains("int a;\n#include <string.h>\n"));
        assert!(!context.contains("int32_t"));
        assert!(!context.contains("memcpy"));
        assert!(!context.contains("Foo::get"));
    }

    #[test]
    fn test_process_include_stack_no_includes() {
        let code = "# 1 \"a.cpp\"\n# 1 \"<built-in>\" 1\n# 1 \"a.cpp\" 2\nint a;\n";
        let (context, last_region) = process_include_stack(code, &[]).unwrap();
        assert_eq!(context, "# 1 \"a.cpp\"\n# 1 \"<built-in>\" 1\n");
        assert_eq!(last_region, "int a;\n");
    }
}
