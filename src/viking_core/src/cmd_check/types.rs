use colored::Colorize;

use crate::ui;

/// A mismatch of symbol references
#[derive(Debug)]
pub struct ReferenceDiff {
    pub referenced_symbol: u32,
    pub expected_ref_in_decomp: Option<u32>,
    pub actual_ref_in_decomp: u32,
    pub expected_symbol_name: String,
    pub actual_symbol_name: String,
    pub expected_translation_unit: Option<String>,
    pub actual_translation_unit: Option<String>,
    pub extra_comment: Option<String>,
}

impl std::fmt::Display for ReferenceDiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/checks.rs#L109
        writeln!(f,
            "incorrect reference; expected to see {ref} {ref_name}",
            ref=ui::Addr32Format::new(self.referenced_symbol),
            ref_name=ui::SymbolNameFormat::new(&self.expected_symbol_name),
        )?;
        if let Some(unit) = &self.expected_translation_unit {
            writeln!(f, "--> :: in {}", unit.green())?;
        }
        writeln!(
            f,
            "--> decomp source code is referencing {actual} {actual_name}",
            actual = ui::Addr32Format::new(self.actual_ref_in_decomp),
            actual_name = ui::SymbolNameFormat::new(&self.actual_symbol_name),
        )?;
        if let Some(unit) = &self.actual_translation_unit {
            writeln!(f, "--> :: in {}", unit.green())?;
        }
        if let Some(expected) = self.expected_ref_in_decomp {
            writeln!(
                f,
                "--> expected to see {expected} to match original code",
                expected = ui::Addr32Format::new(expected),
            )?;
        }
        if let Some(comment) = &self.extra_comment {
            writeln!(f, "--> {}", comment.italic())?;
        }
        Ok(())
    }
}

/// A symbol is not placed in the right translation unit
#[derive(Debug)]
pub struct TranslationUnitDiff {
    pub referenced_symbol: u32,
    pub referenced_symbol_name: String,
    pub expected_translation_unit: String,
    pub actual_translation_unit: String,
    pub extra_comment: Option<String>,
}

impl std::fmt::Display for TranslationUnitDiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/checks.rs#L109
        writeln!(f,
            "incorrect translation unit for {ref} {ref_name}",
            ref=ui::Addr32Format::new(self.referenced_symbol),
            ref_name=ui::SymbolNameFormat::new(&self.referenced_symbol_name),
        )?;
        writeln!(
            f,
            "--> expected to be in {}",
            self.expected_translation_unit.green()
        )?;
        writeln!(
            f,
            "--> decomp symbol is in {}",
            self.actual_translation_unit.green()
        )?;
        if let Some(comment) = &self.extra_comment {
            writeln!(f, "--> {}", comment.italic())?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum MismatchCause {
    FunctionSize,
    Register,
    Mnemonic,
    BranchTarget,
    FunctionCall(ReferenceDiff),
    DataReference(ReferenceDiff),
    Immediate,
    OperandDiff,
    TranslationUnit(TranslationUnitDiff),
    InternalError(String),
}

impl std::fmt::Display for MismatchCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/checks.rs#L147
        match &self {
            Self::FunctionSize => write!(f, "wrong function size"),
            Self::Register => write!(f, "wrong register"),
            Self::Mnemonic => write!(f, "wrong mnemonic"),
            Self::BranchTarget => write!(f, "wrong branch target"),
            Self::FunctionCall(diff) => write!(f, "wrong function call\n{diff}"),
            Self::DataReference(diff) => write!(f, "wrong data reference\n{diff}"),
            Self::Immediate => write!(f, "wrong immediate"),
            Self::OperandDiff => write!(f, "different operands"),
            Self::TranslationUnit(diff) => write!(f, "wrong translation unit\n{diff}"),
            Self::InternalError(msg) => write!(f, "internal error: {}", msg),
        }
    }
}

#[derive(Debug)]
pub struct Mismatch {
    /// Address of the mismatch in the original
    pub addr_orig: u32,
    /// Address of the mismatch in the decomp
    #[allow(unused)] // field exists before the rewrite
    pub addr_decomp: u32,
    pub cause: MismatchCause,
}

impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/checks.rs#L169
        write!(
            f,
            "mismatch at {}: {}",
            ui::Addr32Format::new(self.addr_orig),
            self.cause,
        )
    }
}
