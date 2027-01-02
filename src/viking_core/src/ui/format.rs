use std::fmt::{self, Display};

use colored::Colorize;

use cu::pre::*;

use crate::demangle;
use crate::pyinterop::pre::*;
use crate::ui::slop;

/// Format a mangled symbol name for display. Show as `{demangled} ({mangled})`
pub struct SymbolNameFormat<'a, 'b> {
    name: &'a str,
    color: bool,
    dim: bool,
    file: Option<&'b str>,
    line: Option<u32>,
}
impl<'a> SymbolNameFormat<'a, 'static> {
    pub fn new(name: &'a str) -> Self {
        Self {
            name,
            color: true,
            dim: true,
            file: None,
            line: None,
        }
    }
}
impl<'a> SymbolNameFormat<'a, '_> {
    /// Set if the format should contain color codes
    pub fn color(mut self, color: bool) -> Self {
        self.color = color;
        self.dim = color;
        self
    }
    /// Set if the format should dim extra information
    pub fn dim(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }
    /// Set the source location
    pub fn location<'b>(self, file: &'b str, line: u32) -> SymbolNameFormat<'a, 'b> {
        SymbolNameFormat {
            name: self.name,
            color: self.color,
            dim: self.dim,
            file: Some(file),
            line: Some(line),
        }
    }
    /// Set the source file without line number
    pub fn file<'b>(self, file: &'b str) -> SymbolNameFormat<'a, 'b> {
        SymbolNameFormat {
            name: self.name,
            color: self.color,
            dim: self.dim,
            file: Some(file),
            line: self.line,
        }
    }
}
impl Display for SymbolNameFormat<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match demangle::demangle_str(self.name) {
            Ok(demangled) => {
                if self.color {
                    write!(f, "{} ({})", demangled.blue(), self.name.blue().dimmed())?;
                } else if self.dim {
                    write!(f, "{} ({})", demangled, self.name.dimmed())?;
                } else {
                    write!(f, "{} ({})", demangled, self.name)?;
                }
            }
            Err(_) => {
                if self.color {
                    write!(f, "{}", self.name.blue())?;
                } else {
                    write!(f, "{}", self.name)?;
                }
            }
        }
        if let Some(file) = self.file {
            if self.color {
                write!(f, " {}", file.green())?;
            } else if self.dim {
                write!(f, " {}", file.dimmed())?;
            } else {
                write!(f, " {file}")?;
            }
            if let Some(line) = self.line {
                if self.color {
                    write!(f, "{}", format!(":{line}").green())?;
                } else if self.dim {
                    write!(f, "{}", format!(":{line}").dimmed())?;
                } else {
                    write!(f, ":{line}")?;
                }
            }
        }
        Ok(())
    }
}

pub struct Addr32Format {
    addr: u32,
    color: bool,
}
impl Addr32Format {
    pub fn new(addr: u32) -> Self {
        Self { addr, color: true }
    }
    pub fn color(mut self, color: bool) -> Self {
        self.color = color;
        self
    }
}
impl Display for Addr32Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.color {
            write!(f, "{}", format!("0x{:08x}", self.addr).green())
        } else {
            write!(f, "0x{:08x}", self.addr)
        }
    }
}
pub struct Addr64Format {
    addr: u64,
    color: bool,
}
impl Addr64Format {
    pub fn new(addr: u64) -> Self {
        Self { addr, color: true }
    }
    pub fn color(mut self, color: bool) -> Self {
        self.color = color;
        self
    }
}
impl Display for Addr64Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.color {
            write!(f, "{}", format!("0x{:016x}", self.addr).green())
        } else {
            write!(f, "0x{:016x}", self.addr)
        }
    }
}

//
// /// Format an address for display
// #[pyfunction]
// pub fn format_address(addr: u64) -> String {
//     // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/ui.rs#L42
//     format!("{addr:#x}").green().to_string()
// }

/// Wrap an input for display in terminal, prefixing each line with `indent`
pub fn wrap<T: Display>(input: T, indent: &str) -> impl Display {
    slop::WrapTerminalIndent(input, indent)
}

/// Human readable byte size, using SI units (1 KB = 1000 B).
pub struct ByteFormat(pub u32);
impl std::fmt::Display for ByteFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const UNITS: [(u32, &str); 3] = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "KB")];
        let bytes = self.0;
        let precision = f.precision().unwrap_or(2);
        for (scale, unit) in UNITS {
            if bytes >= scale {
                let value = bytes as f64 / scale as f64;
                return write!(f, "{value:.precision$} {unit}");
            }
        }
        write!(f, "{bytes} B")
    }
}

/// Percentage format
#[derive(Display)]
#[display("{:.2}%", self.0 as f32 * 100f32 / self.1 as f32)]
pub struct Percent(pub u32, pub u32);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_byte_format() {
        assert_eq!(ByteFormat(0).to_string(), "0 B");
        assert_eq!(ByteFormat(999).to_string(), "999 B");
        assert_eq!(ByteFormat(1000).to_string(), "1.00 KB");
        assert_eq!(ByteFormat(1500).to_string(), "1.50 KB");
        assert_eq!(ByteFormat(12_345_678).to_string(), "12.35 MB");
        assert_eq!(ByteFormat(u32::MAX).to_string(), "4.29 GB");
        assert_eq!(format!("{:.1}", ByteFormat(1_250_000)), "1.2 MB");
    }
}
