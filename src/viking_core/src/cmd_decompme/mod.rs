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
    mod split_into_chunks;
    pub use split_into_chunks::*;
    mod strip_comments;
    pub use strip_comments::*;
    mod split_into_lines;
    pub use split_into_lines::*;
    mod load_compdb_fast;
    pub use load_compdb_fast::*;
    mod lexical_tree;
    pub use lexical_tree::*;
}
