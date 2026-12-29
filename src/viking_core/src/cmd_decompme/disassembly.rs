use std::fmt::Write;

use bad64::{self, Imm, Operand};

use crate::elf;
use crate::fl;

/// Create the disassembly for the original function suitable
/// as the target to match against
pub fn create_disassembly(info: &fl::Info, func: &elf::VBytes<'_>) -> cu::Result<String> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L424
    let func_name = info.name();
    let mut disassembly = format!("{func_name}:\n");

    let iter = bad64::disasm(func, func.addr as u64);

    for insn in iter {
        let insn = match insn {
            Ok(x) => x,
            Err(e) => {
                cu::bail!("failed to disassemble: {e:?}");
            }
        };
        // Reimplement fmt::Display to use relative offsets rather
        // than absolute addresses for labels.
        let _ = write!(disassembly, "{}", insn.op());
        for (index, op) in insn.operands().iter().enumerate() {
            // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/tools/decompme.rs#L401
            if index != 0 {
                let _ = write!(disassembly, ",");
            }

            match op {
                Operand::Label(Imm::Unsigned(x)) => {
                    let _ = write!(disassembly, " {}", x.wrapping_sub(insn.address()));
                }
                _ => {
                    let _ = write!(disassembly, " {op}");
                }
            }
        }

        disassembly.push('\n');
    }

    Ok(disassembly)
}
