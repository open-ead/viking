use cu::pre::*;

use crate::config::Config;

/// Dump the LLVM IR of a function
///
/// Extra args after -- are passed to the clang driver
#[derive(Debug, clap::Parser)]
#[clap(bin_name = "irdump")]
pub struct Args {
    /// Specify the version to use
    #[clap(long)]
    pub version: Option<String>,

    /// Source file to compile and dump the IR. Required if source file cannot be automatically
    /// determined from the function name
    #[clap(short = 's', long)]
    pub source_file: Option<String>,

    /// If compiling a different scratch source file, this overrides the file to match "file" key
    /// in the compile_commands.json to derive the compile command from.
    ///
    /// When omitted, the same source file is used.
    #[clap(short = 'S', long)]
    pub compdb_file: Option<String>,

    /// Output file path (stdout by default, or use `-` for stdout)
    #[clap(short = 'o', long)]
    pub output: Option<String>,

    /// Save the stderr of the compiler to a file for debugging or inspecting raw output
    #[clap(short = 'E', long)]
    pub save_stderr: Option<String>,

    /// Save the stdout of the compiler to a file for debugging or inspecting raw output
    #[clap(short = 'O', long)]
    pub save_stdout: Option<String>,

    /// Emit the full IR for the compilation unit rather than filter by the function
    ///
    /// If specified together with --source, the function name is optional
    #[clap(long)]
    pub full: bool,

    /// Emit the IR after each pass (passes -print-after-all to LLVM)
    #[clap(long)]
    pub passes: bool,

    /// Translation unit hint to disambiguate symbol names that exist in multiple TUs
    #[clap(short = 'T', long)]
    pub translation_unit: Option<String>,

    /// Name of the function to dump the LLVM IR for
    ///
    /// If missing, --full -s SOURCE_FILE must be specified
    pub function_name: Option<String>,

    /// Extra args to pass to the clang driver
    #[clap(last = true /* force after -- */)]
    pub clang_args: Vec<String>,
}

/// Parse the args. If None is returned, the help or error message
/// has already been printed
pub fn parse_args(config: &Config, cli_args: &[String]) -> Option<Args> {
    // need to put a arg[0] as the placeholder for the binary
    let mut args: Args = cu::cli::try_parse(
        std::iter::once("irdump").chain(cli_args.iter().map(|x| x.as_str())),
        true,
    )?;

    if args.version.is_none() {
        args.version = config.repo.default_version.clone();
    }

    Some(args)
}
