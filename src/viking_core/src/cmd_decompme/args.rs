use colored::Colorize;
use cu::pre::*;
use strum::{EnumMessage, VariantArray};

use crate::config::Config;

// REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L18

/// Upload a function to decomp.me.
#[derive(Debug, clap::Parser)]
#[clap(bin_name = "decompme")]
pub struct Args {
    /// Specify the version to use
    #[clap(long)]
    pub version: Option<String>,

    /// API endpoint base for decomp.me
    #[clap(long, default_value = r#"https://decomp.me"#)]
    pub decomp_me_api: String,

    /// Override the path to compilation database
    #[clap(short = 'p', long)]
    pub compilation_database: Option<String>,

    /// Source file to preprocess and upload. Required if source file cannot be automatically
    /// determined
    #[clap(short = 's', long)]
    pub source_file: Option<String>,

    /// Skip using libclang to parse the context and extract the source function.
    #[clap(short = 'N', long)]
    pub no_find_function: bool,

    /// Specify the level to reduce the context to reduce the request size. (-Rhelp for details)
    #[clap(short = 'R', long, value_name = "LEVEL", value_parser = ContextReductionLevel::parse_from_arg)]
    context_reduction_level: Option<ContextReductionLevel>,

    /// Export the context to a path.
    ///
    /// The context is what would be uploaded to the "Context" tab in decomp.me
    #[clap(long)]
    pub export_context: Option<String>,

    /// Export the source code to a path
    ///
    /// The source code is what would be uploaded to the "Source code" tab in decomp.me
    #[clap(long)]
    pub export_source: Option<String>,

    /// Export the target disassembly to a path
    #[clap(long)]
    pub export_target: Option<String>,

    /// Export the current disassembly to a path
    #[clap(long)]
    pub export_current: Option<String>,

    /// Export the compiler flags to a path
    #[clap(long)]
    pub export_compiler_flags: Option<String>,

    /// Do not actually upload. May be combined with the --export-* flags
    /// to only export data.
    #[clap(short = 'n', long)]
    pub dry_run: bool,

    /// Upload without confirmation
    #[clap(short = 'y', long, conflicts_with = "dry_run")]
    pub no_confirm: bool,

    /// Translation unit hint to disambiguate symbol names that exist in multiple TUs
    #[clap(short = 'T', long)]
    pub translation_unit: Option<String>,

    /// Name of the function to upload
    pub function_name: String,
}
impl Args {
    pub fn context_reduction_level(&self) -> ContextReductionLevel {
        self.context_reduction_level.unwrap_or_default()
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, PartialOrd, EnumMessage, VariantArray)]
pub enum ContextReductionLevel {
    /// No reduction; use the preprocessor output as-is. This is mostly only for debugging purposes.
    NoReduction,
    /// Un-include system headers, strip comments and other preprocessor metadata.
    #[default]
    Fast,
    /// Large-window lexical reduction with a low risk of changing implementation of
    /// unrelated functions.
    LargeWindow,
    /// Small-window lexical reduction.
    /// Make the request as small as possible in a reasonable amount of time. High risk
    /// to change unrelated functions.
    SmallWindow,
    /// Max reduction. This should not be used unless the context must be made as small as possible.
    /// Takes an extremely large amount of time.
    Max,
}
impl ContextReductionLevel {
    fn parse_from_arg(s: &str) -> cu::Result<Self> {
        match Self::parse_from_arg_imp(s) {
            Ok(x) => Ok(x),
            Err(e) => {
                let mut help = if s == "help" {
                    "see help below\n\n".to_string()
                } else {
                    format!("{e}\n\n")
                };
                help += "Available context reduction levels:\n";
                for (i, value) in Self::VARIANTS.iter().enumerate() {
                    let desc = value
                        .get_documentation()
                        .unwrap_or_default()
                        .replace("\n", " ");
                    help += "  ";
                    help += &format!("-R{i}").bold().green().to_string();
                    help += ": ";
                    if *value == Self::default() {
                        help += &"(default) ".bright_yellow().to_string();
                    }
                    help += &desc;
                    help += "\n";
                }

                help += "\nEach level also includes all previous levels.";
                cu::bail!("{help}");
            }
        }
    }
    fn parse_from_arg_imp(s: &str) -> cu::Result<Self> {
        let i = cu::parse::<usize>(s)?;
        Ok(*cu::check!(Self::VARIANTS.get(i), "out of range: {i}")?)
    }
}

/// Parse the args. If None is returned, the help or error message
/// has already been printed
pub fn parse_args(config: &Config, cli_args: &[String]) -> Option<Args> {
    // need to put a arg[0] as the placeholder for the binary
    let mut args: Args = cu::cli::try_parse(
        std::iter::once("decompme").chain(cli_args.iter().map(|x| x.as_str())),
        true,
    )?;

    if args.version.is_none() {
        args.version = config.repo.default_version.clone();
    }

    Some(args)
}
