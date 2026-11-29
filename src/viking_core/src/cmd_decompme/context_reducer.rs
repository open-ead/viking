use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::range::Range;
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
    source: &str,
    context: String,
    level: ContextReductionLevel,
) -> cu::Result<String> {
    if level == ContextReductionLevel::NoReduction {
        cu::debug!("context reduction is disabled, skipping");
        return Ok(context);
    }

    let mut metrics = Metrics::new(&context);
    let mut known_good_context = context.clone();

    let pass = "uninclude system headers";
    let context = uninclude_includes(&context, system_include_paths);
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

    if args.export_current.is_none() {
        // skip the compilation below, which takes a few seconds
        if level <= ContextReductionLevel::MechanicalPass {
            return Ok(context);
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
        run_compiler(&compile_args, source, &context, true),
        "failed to compile context"
    )?;
    let current = cu::check!(current, "failed to get current disassembly")?;
    if let Some(path) = &args.export_current {
        cu::debug!("exporting current disassembly to: {path}");
        cu::fs::write(path, &current.disassembly)?;
        ui::note!("current disassembly exported to {path}");
    }

    if level <= ContextReductionLevel::MechanicalPass {
        return Ok(context);
    }

    ui::print_step("reducing context...");

    macro_rules! check_disassemly {
        ($pass:ident, $known_good_context:ident, $context:ident) => {
            let next = cu::check!(
                run_compiler(
                    &compile_args,
                    source,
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

    let pass = "reduce by chunks";
    let previous_context = context;
    let context = cu::check!(
        run_range_reduction(
            pass,
            &compile_args,
            &current,
            source,
            &previous_context,
            slop::split_into_chunks,
            // start from the single-chunk pass directly, as the chunks
            // are already big
            Some(1),
            None,
            // single iteration gives a good enough result
            Some(1),
        ),
        "failed to reduce context by chunks"
    )?;
    metrics.update(&context);
    metrics.print(pass);
    check_disassemly!(pass, known_good_context, context);

    if level <= ContextReductionLevel::ChunkPass {
        return Ok(context);
    }

    let pass = "reduce by lines";
    let previous_context = context;
    let context = cu::check!(
        run_range_reduction(
            pass,
            &compile_args,
            &current,
            source,
            &previous_context,
            slop::split_into_lines,
            None,
            Some(63),
            Some(1),
        ),
        "failed to reduce context by lines"
    )?;
    metrics.update(&context);
    metrics.print(pass);
    check_disassemly!(pass, known_good_context, context);

    let pass = "reduce by lines (small window)";
    let previous_context = context;
    let context = cu::check!(
        run_range_reduction(
            pass,
            &compile_args,
            &current,
            source,
            &previous_context,
            slop::split_into_lines,
            None,
            None,
            Some(3),
        ),
        "failed to reduce context by lines"
    )?;
    metrics.update(&context);
    metrics.print(pass);
    check_disassemly!(pass, known_good_context, context);

    Ok(context)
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

/// Uninclude includes that are from one of the include_paths.
/// This must be processed before the preprocessor metadata lines (lines that start with #)
fn uninclude_includes(code: &str, include_paths: &[String]) -> String {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L201
    let mut result = String::with_capacity(code.len());

    // The current include stack.
    struct Include<'a> {
        file: &'a str,
        is_system_header: bool,
    }
    let mut include_stack: Vec<Include> = Vec::new();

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
                        for path in include_paths {
                            if let Some(relative_include) = file.strip_prefix(path) {
                                result
                                    .push_str(&format!("#include <{}>\n", &relative_include[1..]));
                                break;
                            }
                        }
                    }
                } else if flags.contains(&"2") {
                    // End of an included file.
                    let popped = include_stack.pop();
                    assert!(popped.is_some(), "cannot pop empty include stack");

                    if let Some(current_include) = include_stack.last() {
                        assert_eq!(current_include.file, file);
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
    }

    result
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
    context: &str,
    mut tree: slop::LexicalTree,
    bytes_window: Range<usize>,
    max_iterations_per_window: usize,
) -> cu::Result<String> {
    let start = Instant::now();
    let num_threads = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4);
    let mut window = bytes_window.start.min(tree.len() / num_threads).max(1);
    let end_window = bytes_window.end;
    let mut message_buf = Vec::with_capacity(num_threads);
    let mut removable = Vec::with_capacity(num_threads);
    let mut removable_ok_buf = Vec::with_capacity(num_threads);

    while window > end_window {
        let mut cur_window_iterations = 0;
        let mut did_remove = false;
        let mut cur_end = usize::MAX;
        while cur_end > 0 {
            let tree_len = tree.len();
            cur_end = cur_end.min(tree_len);
            {
                let mut stderr = std::io::stderr().lock();
                let _ = write!(
                    stderr,
                    "\r\x1b[2K[{} using {} threads] window: {}, {} ({})",
                    pass_name.bright_cyan(),
                    num_threads,
                    ui::ByteFormat(window as u32),
                    ui::Percent(
                        (tree_len - cur_end) as u32,
                        tree_len as u32
                    ),
                    ui::ByteFormat(tree_len as u32)
                );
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
                        let mut test_code = String::with_capacity(tree_len);
                        // for testing we do not need have indentation
                        tree.fill_code_with_spans_removed(&mut test_code, &[(start,real_end)], 0);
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
                if let Some(x) = temp_disassembly? && &x == expected {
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
                            let mut test_code = String::with_capacity(tree_len);
                            tree.fill_code_with_spans_removed(&mut test_code, &removable[0..=i], 0);
                            let out = run_compiler(compile_args, source, &test_code, false);
                            let _ = send.send((i, out));
                        });
                    }
                });
                removable_ok_buf.clear();
                for _ in 0..removable.len() {
                    removable_ok_buf.push(false);
                }
                drop(send);
                for (i, temp_disassembly) in recv {
                    if let Some(x) = temp_disassembly? && &x == expected {
                        // 0..=i is removable
                        removable_ok_buf[i] = true;
                    }
                }
                let keep = 1 + removable_ok_buf[1..].iter().take_while(|x|**x).count();
                if keep < removable.len()  {
                    cur_end = removable[keep].1;
                    removable.truncate(keep);
                }
            }
            for (start, end) in removable.iter().copied() {
                tree.remove(start, end);
                did_remove = true;
            }
            cur_window_iterations += 1;
            let mut shrink_window = !did_remove;
            if !shrink_window && cur_window_iterations >= max_iterations_per_window {
                shrink_window = true;
            }
            if shrink_window {
                window /= 4;
            }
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

#[allow(clippy::too_many_arguments)]
fn run_range_reduction<RANGE: Fn(&str) -> Vec<(usize, usize)>>(
    pass_name: &str,
    compile_args: &RunCompilerArgs,
    expected: &CompilerTestOutput,
    source: &str,
    context: &str,
    range_fn: RANGE,
    initial_window: Option<usize>,
    end_window: Option<usize>,
    max_iteration_per_window: Option<usize>,
) -> cu::Result<String> {
    let start = Instant::now();
    let mut code_blocks = format_range_code_blocks(context, range_fn(context));
    let num_threads = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4);
    let mut window = initial_window.unwrap_or((code_blocks.len() / num_threads).max(1));
    let mut message_buf = Vec::with_capacity(num_threads);
    let mut removable = Vec::with_capacity(num_threads);
    let mut removable_ok_buf = Vec::with_capacity(num_threads);
    let end_window = end_window.unwrap_or(0);

    while window > end_window {
        let mut cur_window_iterations = 0;
        let mut code_blocks_len = code_blocks.len();
        let mut did_remove = false;
        let cap = code_blocks.iter().map(|x| x.len()).sum::<usize>();
        let mut current_end = code_blocks.len();
        while current_end > 0 {
            {
                let mut stderr = std::io::stderr().lock();
                let _ = write!(
                    stderr,
                    "\r\x1b[2K[{} using {num_threads} threads] window: {window}, {} ({} blocks)",
                    pass_name.bright_cyan(),
                    ui::Percent(
                        code_blocks.len() as u32 - current_end as u32,
                        code_blocks.len() as u32
                    ),
                    code_blocks_len
                );
                let _ = stderr.flush();
            }
            // each process will take approximately the same time so we will
            // just spawn and join in local groups instead of using a more complicated
            // thread pool
            let (send, recv) = mpsc::channel();
            rayon::scope(|s| {
                let mut end = current_end;
                for _ in 0..num_threads {
                    let mut count = 0;
                    let mut start = end;
                    while count < window {
                        if start == 0 {
                            break;
                        }
                        start -= 1;
                        if !code_blocks[start].is_empty() {
                            count += 1;
                        }
                    }
                    if end <= start {
                        break;
                    }
                    // submit a job for testing from start..end
                    // explicitly move a reference into the closure
                    let send = &send;
                    let code_blocks = &code_blocks;
                    s.spawn(move |_| {
                        let mut test_context = String::with_capacity(cap);
                        for block in &code_blocks[..start] {
                            test_context.push_str(block);
                        }
                        for block in &code_blocks[end..] {
                            test_context.push_str(block);
                        }
                        let temp_disassembly =
                            run_compiler(compile_args, source, &test_context, false);
                        let _ = send.send((start, end, temp_disassembly));
                    });
                    end = start;
                }
            });
            message_buf.clear();
            drop(send);
            message_buf.extend(recv);
            message_buf.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
            // ranges that can be removed individually, sorted by start descending
            removable.clear();
            for (start, end, temp_disassembly) in message_buf.drain(..) {
                current_end = start;
                match temp_disassembly? {
                    Some(x) if &x == expected => removable.push((start, end)),
                    _ => {
                        // no or different output - this chunk is important
                    }
                }
            }
            if removable.len() > 1 {
                // each range was tested by removing it alone, but removing all of them
                // together can still change the output (for example, A and B are
                // redundant declarations, so either one can be removed, but not both)
                let (send, recv) = mpsc::channel();
                rayon::scope(|s| {
                    // test removing 0..=i together
                    for i in 1..removable.len() {
                        let send = &send;
                        let code_blocks = &code_blocks;
                        let removable = &removable;
                        s.spawn(move |_| {
                            let mut test_context = String::with_capacity(cap);
                            for (j, block) in code_blocks.iter().enumerate() {
                                if block.is_empty() {
                                    continue;
                                }
                                if !removable[..=i].iter().any(|(start, end)| (*start..*end).contains(&j)) {
                                    test_context.push_str(block);
                                }
                            }
                            let temp_disassembly = run_compiler(compile_args, source, &test_context, false);
                            let _ = send.send((i, temp_disassembly));
                        })
                    }
                });
                removable_ok_buf.clear();
                for _ in 0..removable.len() {
                    removable_ok_buf.push(false);
                }
                drop(send);
                for (i, temp_disassembly) in recv {
                    match temp_disassembly? {
                        Some(x) if &x == expected => {
                            // 0..=i is removable
                            removable_ok_buf[i] = true;
                        }
                        _ => {
                            // no or different output, this chunk is important
                        }
                    }
                }

                // removable[0] can always be removed
                let keep = 1 + removable_ok_buf[1..].iter().take_while(|x|**x).count();
                if keep < removable.len()  {
                    current_end = removable[keep].1;
                    removable.truncate(keep);
                }
            }
            for (start, end) in removable.iter().copied() {
                code_blocks_len -= end - start;
                for code in &mut code_blocks[start..end] {
                    // setting the block to empty rather than removing the vec, which causes
                    // the blocks to shift
                    code.clear();
                }
                did_remove = true;
            }
        }
        cur_window_iterations += 1;
        let mut shrink_window = !did_remove;
        if !shrink_window && let Some(max) = max_iteration_per_window && cur_window_iterations >= max {
            shrink_window = true;
        }
        if shrink_window {
            // re-format the code
            code_blocks = {
                let code = code_blocks.join("");
                format_range_code_blocks(&code, range_fn(&code))
            };
            window /= 2;
        }
    }
    let code_blocks_len = code_blocks.iter().filter(|x|!x.is_empty()).count();
    let output = code_blocks.join("");
    {
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(
            stderr,
            "\r\x1b[2K[{}] done in {:.02}s, {} ({} blocks)",
            pass_name.bright_cyan(),
            start.elapsed().as_secs_f32(),
            ui::ByteFormat(output.len() as u32),
            code_blocks_len
        );
        let _ = stderr.flush();
    }
    Ok(output)
}

// normalize the code blocks so we can just concatenate them
fn format_range_code_blocks(code: &str, ranges: Vec<(usize, usize)>) -> Vec<String> {
    ranges
        .into_iter()
        .flat_map(|(start, end)| {
            let x = code[start..end].trim_end();
            if x.trim_start().is_empty() {
                return None;
            }
            Some(format!("{x}\n"))
        }).collect()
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
