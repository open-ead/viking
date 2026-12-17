mod args;
pub use args::*;
mod driver;
pub use driver::run;

mod context_reducer;
mod disassembly;
mod source_info;
mod upload_scratch;

// LLM generated code dump ground
mod slop {
    mod strip_comments;
    pub use strip_comments::*;
    mod load_compdb_fast;
    pub use load_compdb_fast::*;
    mod lexical_tree;
    pub use lexical_tree::*;
    mod wrap_no_unused;
    pub use wrap_no_unused::*;
}
