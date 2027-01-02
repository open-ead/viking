use capstone as cs;
use colored::Colorize;
use cs::arch::arm64::{Arm64Insn, Arm64Operand, Arm64OperandType};
use itertools::Itertools;
use rustc_hash::FxHashMap;
use std::iter::zip;

use cu::pre::*;

use crate::config::Config;
use crate::elf;
use crate::fl;
use crate::ui;

use crate::cmd_check::capstone_util::*;
use crate::cmd_check::{Args, Mismatch, MismatchCause, ReferenceDiff};

// REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/checks.rs

pub struct Checker<'config, 'fl, 'dl> {
    /// The config for the checker
    config: &'config Config,
    /// CLI arguments
    args: Args,
    /// The file list
    file_list: &'fl fl::FileList,
    /// The decomp ELF
    decomp: elf::ElfInfoMmap,
    /// The original ELF
    original: elf::ElfInfoInMemory,
    /// The original functions loaded from the file list
    original_functions: fl::InfoAddrMap,
    /// The original data symbols (TODO: the file list format needs to track these by TU)
    data_symbols: &'dl fl::DataSymbolMap,
}

/// Per-checker state
#[derive(Default)]
pub struct CheckerState {
    // Keep track of registers that are used with ADRP so that we can check global data
    // references even when data is not placed at the same addresses
    // as in the original executable.
    /// Stores seem ADRP immediates per register
    adrp_imm_pair: FxHashMap<cs::RegId, (u64, u64)>,
}
impl CheckerState {
    fn reset(&mut self) {
        // self.gprs0.clear();
        // self.gprs1.clear();
        // self.adrp_pair_registers.clear();
        self.adrp_imm_pair.clear();
    }
    fn forget_modified_registers(&mut self, detail: &cs::InsnDetail) {
        for reg in detail.regs_write() {
            self.adrp_imm_pair.remove(reg);
        }
    }
}
impl<'config, 'fl, 'dl> Checker<'config, 'fl, 'dl> {
    #[cu::context("failed to construct checker")]
    pub fn new(
        config: &'config Config,
        args: &Args,
        decomp: elf::ElfInfoMmap,
        original: elf::ElfInfoInMemory,
        file_list: &'fl fl::FileList,
        data_symbols: &'dl fl::DataSymbolMap,
    ) -> cu::Result<Self> {
        let original_functions = file_list.make_addr_map();

        Ok(Self {
            config,
            args: args.clone(),
            file_list,
            decomp,
            original,
            original_functions,
            data_symbols,
        })
    }
}

impl Checker<'_, '_, '_> {
    /// Check a function for match given the function info.
    ///
    /// The info must be decompiled (not L/U) and contain a mangled name
    pub fn check_function(
        &self,
        cs: &mut cs::Capstone,
        state: &mut CheckerState,
        info: &fl::Info,
        // orig_addr: u32,
        // orig_size: u32,
        // decomp_addr: u32,
        // decomp_size: u32,
        // orig_fn: &elf::VBytes,
        // decomp_fn: &elf::Function,
    ) -> cu::Result<Option<Mismatch>> {
        let orig_size = info.size;
        let orig_addr = info.offset;
        let decomp_syms = self.decomp.get_symbols_by_names(info.names());
        let Some(decomp_sym) = decomp_syms.first() else {
            if info.names().len() == 1 {
                cu::bail!("function not found in decomp: {}", info.name())
            } else {
                cu::bail!(
                    "function not found in decomp: any of {}",
                    info.names().join(", ")
                )
            }
        };
        let decomp_sym = if decomp_syms.len() > 1 {
            // since the function name is only unique within each TU,
            // we must know which TU to check
            let object = cu::check!(
                self.file_list.object_from_info(info),
                "unexpected: info is not in any object in the file list"
            )?;
            let expected_unit = &object.name;

            let mut actuals = Vec::with_capacity(decomp_syms.len());
            let mut found = None;
            for sym in &decomp_syms {
                let Some(actual_unit) = self.decomp.get_symbol_translation_unit(sym) else {
                    continue;
                };
                let actual_unit = actual_unit.rel_source_path_display(&self.config);
                if &actual_unit == expected_unit {
                    found = Some(sym);
                    break;
                }
                actuals.push(actual_unit);
            }
            let Some(z) = found else {
                cu::bail!(
                    "cannot determine the decomp function to check: expected translation unit {}, found the symbol in multiple other translation units: {}",
                    expected_unit.green(),
                    actuals.join(", ").green()
                );
            };
            z
        } else {
            decomp_sym
        };

        let decomp_size = decomp_sym.st_size as u32;
        let decomp_addr = decomp_sym.st_value as u32;

        if orig_size != decomp_size {
            return Ok(Some(Mismatch {
                addr_orig: orig_addr,
                addr_decomp: decomp_addr,
                cause: MismatchCause::FunctionSize,
            }));
        }
        let orig_fn = cu::check!(
            self.original.get_vm_bytes(orig_addr, orig_size),
            "failed to get original function code at 0x{orig_addr:x}, size=0x{orig_size:x}"
        )?;
        let decomp_fn = cu::check!(
            self.decomp.get_vm_bytes(decomp_addr, decomp_size),
            "failed to get decomp function code at 0x{decomp_addr:x}, size=0x{decomp_size:x}"
        )?;

        state.reset();
        let mut instructions = try_map_two(&orig_fn, &decomp_fn, |func| {
            cs.disasm_iter(func, func.addr as u64)
        })?;

        // Check every pair of instructions.
        while let (Some(i1), Some(i2)) = (instructions.0.next(), instructions.1.next()) {
            if let Some(mismatch) = self.check_instruction_pair(cs, state, i1, i2, orig_fn)? {
                return Ok(Some(mismatch));
            }
        }

        Ok(None)
    }

    fn check_instruction_pair(
        &self,
        cs: &cs::Capstone,
        state: &mut CheckerState,
        i1: cs::Insn<'_>,
        i2: cs::Insn<'_>,
        orig_fn: elf::VBytes,
    ) -> cu::Result<Option<Mismatch>> {
        let ids = map_two(&i1, &i2, |i| i.id().0);
        if ids.0 != ids.1 {
            return make_mismatch(&i1, &i2, MismatchCause::Mnemonic);
        }

        let detail = try_map_two(&i1, &i2, |insn| cs.insn_detail(insn))?;
        let arch_detail = map_pair(&detail, |d| d.arch_detail());
        let ops = map_pair(&arch_detail, |a| a.arm64().unwrap().operands_ref());

        match ids.0.into() {
            // Branches or function calls.
            Arm64Insn::ARM64_INS_B | Arm64Insn::ARM64_INS_BL => {
                let target = map_ops!(ops[0].imm() as u32);

                // If we are branching outside the function, always treat as a function call
                // since it could be a tail call for B
                if !orig_fn.addr_range().contains(&target.0) {
                    if let Some(mismatch_cause) = self.check_function_call(target.0, target.1) {
                        return make_mismatch(&i1, &i2, mismatch_cause);
                    }
                } else {
                    // Otherwise, it's a simple branch, and both targets must match.
                    if i1.bytes() != i2.bytes() {
                        return make_mismatch(&i1, &i2, MismatchCause::BranchTarget);
                    }
                }
            }

            // Catch ADRP + (ADD/load/store) instruction pairs.
            Arm64Insn::ARM64_INS_ADRP => {
                let reg = map_ops!(ops[0].reg());
                let imm = map_ops!(ops[1].imm() as u64);

                if reg.0 != reg.1 {
                    return make_mismatch(&i1, &i2, MismatchCause::Register);
                }

                // remember the ADRP immediates to check data symbol later
                state.adrp_imm_pair.insert(reg.0, (imm.0, imm.1));
            }

            // Catch ADRP + ADD instruction pairs.
            Arm64Insn::ARM64_INS_ADD => {
                let mut diff_ok = false;

                if ops.0.len() == 3 && ops.1.len() == 3 {
                    if let Arm64OperandType::Imm(_) = Arm64Operand::from(&ops.0[2]).op_type {
                        let dest_reg = map_ops!(ops[0].reg());
                        let reg = map_ops!(ops[1].reg());
                        let imm = map_ops!(ops[2].imm() as u64);

                        if dest_reg.0 != dest_reg.1 || reg.0 != reg.1 {
                            return make_mismatch(&i1, &i2, MismatchCause::Register);
                        }

                        // Is this an ADRP pair we can check?
                        if let Some((adrp_imm0, adrp_imm1)) =
                            state.adrp_imm_pair.get(&reg.0).copied()
                        {
                            let orig_addr = (adrp_imm0 + imm.0) as u32;
                            let decomp_addr = (adrp_imm1 + imm.1) as u32;
                            if let Some(mismatch_cause) =
                                self.check_data_symbol(orig_addr, decomp_addr)
                            {
                                return make_mismatch(&i1, &i2, mismatch_cause);
                            }

                            // If the data symbol reference matches, allow the instructions to be different.
                            diff_ok = true;
                        }
                    }
                }

                if !diff_ok && i1.bytes() != i2.bytes() {
                    return make_mismatch(&i1, &i2, MismatchCause::OperandDiff);
                }

                state.forget_modified_registers(&detail.0);
            }

            // Loads and stores (single or paired).
            id if is_id_in_range(Arm64Insn::ARM64_INS_LD1, Arm64Insn::ARM64_INS_LDXRH, id)
                || is_id_in_range(Arm64Insn::ARM64_INS_ST1, Arm64Insn::ARM64_INS_STXR, id) =>
            {
                let mut diff_ok = false;

                // Check all operands for mismatches, except the Arm64OpMem which will be checked later.
                let mut mem = (None, None);
                for (op1, op2) in zip(ops.0, ops.1) {
                    let op1 = Arm64Operand::from(op1);
                    let op2 = Arm64Operand::from(op2);
                    if let Some(mem1) = op1.op_type.try_mem() {
                        if let Some(mem2) = op2.op_type.try_mem() {
                            cu::ensure!(
                                mem.0.is_none() && mem.1.is_none(),
                                "found more than one OpMem"
                            )?;
                            mem.0 = Some(mem1);
                            mem.1 = Some(mem2);
                            continue;
                        }
                    }

                    if op1 != op2 {
                        return make_mismatch(&i1, &i2, MismatchCause::OperandDiff);
                    }
                }

                let mem = match (mem.0, mem.1) {
                    (Some(x), Some(y)) => (x, y),
                    _ => cu::bail!("didn't find an OpMem: {mem:?}"),
                };

                if mem.0.base() != mem.1.base() {
                    return make_mismatch(&i1, &i2, MismatchCause::Register);
                }

                let reg = mem.0.base();

                // Is this an ADRP pair we can check?
                if let Some((adrp_imm0, adrp_imm1)) = state.adrp_imm_pair.get(&reg).copied() {
                    let orig_addr_ptr = (adrp_imm0 as i64 + mem.0.disp() as i64) as u32;
                    let decomp_addr_ptr = (adrp_imm1 as i64 + mem.1.disp() as i64) as u32;

                    if let Some(mismatch_cause) =
                        self.check_data_symbol_ptr(orig_addr_ptr, decomp_addr_ptr)
                    {
                        return make_mismatch(&i1, &i2, mismatch_cause);
                    }

                    // If the data symbol reference matches, allow the instructions to be different.
                    diff_ok = true;
                }

                if !diff_ok && i1.bytes() != i2.bytes() {
                    return make_mismatch(&i1, &i2, MismatchCause::OperandDiff);
                }

                state.forget_modified_registers(&detail.0);
            }

            // Anything else.
            _ => {
                if i1.bytes() != i2.bytes() {
                    return make_mismatch(&i1, &i2, MismatchCause::OperandDiff);
                }

                state.forget_modified_registers(&detail.0);
            }
        }
        Ok(None)
    }

    /// Check a function call where the original jumps to a function at `orig_addr`, and decomp jumps
    /// to a function at `decomp_addr`. In other words, `orig_addr` and `decomp_addr` should be a
    /// pair of matching reference according to the file list.
    ///
    /// Returns None on success and a MismatchCause on failure.
    fn check_function_call(&self, orig_addr: u32, decomp_addr: u32) -> Option<MismatchCause> {
        let decomp_plt = self.decomp.get_plt_slot_by_addr(decomp_addr);
        let original_plt = self.original.get_plt_slot_by_addr(orig_addr);
        match (decomp_plt, original_plt) {
            (Some(decomp_plt), Some(original_ref)) => {
                // if both reference external functions, this is a library function. It must refer
                // to the same by name
                if decomp_plt.name != original_ref.name {
                    return Some(MismatchCause::FunctionCall(ReferenceDiff {
                        referenced_symbol: orig_addr,
                        expected_ref_in_decomp: None,
                        actual_ref_in_decomp: decomp_addr,
                        expected_symbol_name: original_ref.name.to_string(),
                        actual_symbol_name: decomp_plt.name.to_string(),
                        expected_translation_unit: None,
                        actual_translation_unit: None,
                        extra_comment: Some("(original is an imported function)".to_string()),
                    }));
                }
                return None;
            }
            (None, Some(original_plt)) => {
                let decomp_syms = self.decomp.get_symbols_by_addr(decomp_addr);
                let decomp_sym_names = if decomp_syms.is_empty() {
                    "<bad decomp symbol reference>".to_string()
                } else {
                    decomp_syms
                        .iter()
                        .map(|z| self.decomp.strtab().get(z.st_name))
                        .join(", ")
                };
                // original is referencing a library function, which the decomp should never contain
                return Some(MismatchCause::FunctionCall(ReferenceDiff {
                    referenced_symbol: orig_addr,
                    expected_ref_in_decomp: None,
                    actual_ref_in_decomp: decomp_addr,
                    expected_symbol_name: original_plt.name.to_string(),
                    actual_symbol_name: decomp_sym_names,
                    expected_translation_unit: None,
                    actual_translation_unit: None,
                    extra_comment: Some("(original is an imported function, so the function should not exist in the decomp elf)".to_string())
                }));
            }
            (Some(decomp_plt), None) => {
                // original points to a defined function, but decomp does not
                // this means the function is not yet implemented in the decomp
                let Some(original_info) = self.original_functions.get(&orig_addr) else {
                    return Some(MismatchCause::FunctionCall(ReferenceDiff {
                        referenced_symbol: orig_addr,
                        expected_ref_in_decomp: None,
                        actual_ref_in_decomp: decomp_addr,
                        expected_symbol_name: "<unlisted function in original>".to_string(),
                        actual_symbol_name: decomp_plt.name.to_string(),
                        expected_translation_unit: None,
                        actual_translation_unit: None,
                        extra_comment: Some(format!(
                            "expected to find {} listed as a function in the file list but could not",
                            ui::Addr32Format::new(orig_addr)
                        )),
                    }));
                };

                if !original_info.names().iter().any(|n| n == decomp_plt.name) {
                    let expected_symbol_name = if original_info.name().is_empty() {
                        format!("one of: {}", original_info.names().join(", "))
                    } else {
                        "<unnamed function in file list>".to_string()
                    };
                    return Some(MismatchCause::FunctionCall(ReferenceDiff {
                        referenced_symbol: orig_addr,
                        expected_ref_in_decomp: None,
                        actual_ref_in_decomp: decomp_addr,
                        expected_symbol_name,
                        actual_symbol_name: decomp_plt.name.to_string(),
                        expected_translation_unit: self
                            .file_list
                            .object_from_info(original_info)
                            .map(|o| o.name.to_string()),
                        actual_translation_unit: Some("<.plt section>".to_string()),
                        extra_comment: Some(format!(
                            "(label {} -> {} in the file list if the reference is correct)",
                            ui::Addr32Format::new(orig_addr),
                            decomp_plt.name
                        )),
                    }));
                }

                return None;
            }
            (None, None) => {
                // boths point to a defined function in their respective ELF
                let decomp_syms = self.decomp.get_symbols_by_addr(decomp_addr);
                let original_info = self.original_functions.get(&orig_addr);
                match (decomp_syms.first(), original_info) {
                    (_, None) => {
                        // file list is missing this function
                        let decomp_sym_names = if decomp_syms.is_empty() {
                            "<bad decomp symbol reference>".to_string()
                        } else {
                            decomp_syms
                                .iter()
                                .map(|z| self.decomp.strtab().get(z.st_name))
                                .join(", ")
                        };
                        let extra_comment = format!(
                            "(add {} -> {} in the file list if the reference is correct)",
                            ui::Addr32Format::new(orig_addr),
                            decomp_sym_names
                        );
                        return Some(MismatchCause::FunctionCall(ReferenceDiff {
                            referenced_symbol: orig_addr,
                            expected_ref_in_decomp: None,
                            actual_ref_in_decomp: decomp_addr,
                            expected_symbol_name: "<unlisted function in original>".to_string(),
                            actual_symbol_name: decomp_sym_names,
                            expected_translation_unit: None,
                            actual_translation_unit: decomp_syms
                                .first()
                                .and_then(|z| self.decomp.get_symbol_translation_unit(z))
                                .map(|unit| unit.rel_source_path_display(&self.config)),
                            extra_comment: Some(extra_comment),
                        }));
                    }
                    (None, Some(original_info)) => {
                        let expected_symbol_name = if original_info.name().is_empty() {
                            format!("one of: {}", original_info.names().join(", "))
                        } else {
                            "<unnamed function in file list>".to_string()
                        };
                        return Some(MismatchCause::FunctionCall(ReferenceDiff {
                            referenced_symbol: orig_addr,
                            expected_ref_in_decomp: None,
                            actual_ref_in_decomp: decomp_addr,
                            expected_symbol_name,
                            actual_symbol_name: "<bad decomp symbol reference>".to_string(),
                            expected_translation_unit: self
                                .file_list
                                .object_from_info(original_info)
                                .map(|o| o.name.to_string()),
                            actual_translation_unit: None,
                            extra_comment: None,
                        }));
                    }
                    (Some(decomp_sym), Some(original_info)) => {
                        let actual_symbol_name = decomp_syms
                            .iter()
                            .map(|z| self.decomp.strtab().get(z.st_name))
                            .join(", ");
                        let expected_symbol_name = if original_info.name().is_empty() {
                            format!("one of: {}", original_info.names().join(", "))
                        } else {
                            "<unnamed function in file list>".to_string()
                        };
                        let actual_translation_unit = self
                            .decomp
                            .get_symbol_translation_unit(decomp_sym)
                            .map(|unit| unit.rel_source_path_display(&self.config));
                        let expected_translation_unit = self
                            .file_list
                            .object_from_info(original_info)
                            .map(|o| o.name.to_string());
                        let expected_decomp_syms =
                            self.decomp.get_symbols_by_names(original_info.names());
                        match expected_decomp_syms.first() {
                            None => {
                                return Some(MismatchCause::FunctionCall(ReferenceDiff {
                                    referenced_symbol: orig_addr,
                                    expected_ref_in_decomp: None,
                                    actual_ref_in_decomp: decomp_addr,
                                    expected_symbol_name,
                                    actual_symbol_name,
                                    expected_translation_unit: self
                                        .file_list
                                        .object_from_info(original_info)
                                        .map(|o| o.name.to_string()),
                                    actual_translation_unit,
                                    extra_comment: Some(
                                        "(cannot find the expected symbol name in the decomp elf)"
                                            .to_string(),
                                    ),
                                }));
                            }
                            Some(expected) => {
                                if !expected_decomp_syms
                                    .iter()
                                    .any(|z| z.st_value == decomp_sym.st_value)
                                {
                                    return Some(MismatchCause::FunctionCall(ReferenceDiff {
                                        referenced_symbol: orig_addr,
                                        expected_ref_in_decomp: Some(expected.st_value as u32),
                                        actual_ref_in_decomp: decomp_addr,
                                        expected_symbol_name,
                                        actual_symbol_name,
                                        expected_translation_unit: self
                                            .file_list
                                            .object_from_info(original_info)
                                            .map(|o| o.name.to_string()),
                                        actual_translation_unit,
                                        extra_comment: None,
                                    }));
                                }
                            }
                        }
                        if !self.args.check_placement {
                            // TODO: new format: determines if placement
                            // of the reference should be checked
                            return None;
                        }
                        let (Some(expected_translation_unit), Some(actual_translation_unit)) =
                            (expected_translation_unit, actual_translation_unit)
                        else {
                            return Some(MismatchCause::FunctionCall(ReferenceDiff {
                                referenced_symbol: orig_addr,
                                expected_ref_in_decomp: None,
                                actual_ref_in_decomp: decomp_addr,
                                expected_symbol_name,
                                actual_symbol_name,
                                expected_translation_unit:None,
                                actual_translation_unit:None,
                                extra_comment: Some("(cannot determine the translation unit of the decomp or original reference)".to_string())
                            }));
                        };
                        // perf: don't normalize the path
                        if expected_translation_unit != actual_translation_unit {
                            return Some(MismatchCause::FunctionCall(ReferenceDiff {
                                referenced_symbol: orig_addr,
                                expected_ref_in_decomp: None,
                                // ^ TODO: we can probably get this to
                                // display better error
                                actual_ref_in_decomp: decomp_addr,
                                expected_symbol_name,
                                actual_symbol_name,
                                expected_translation_unit: Some(expected_translation_unit),
                                actual_translation_unit: Some(actual_translation_unit),
                                extra_comment: Some("(decomp is referencing a different translation unit than expected)".to_string())
                            }));
                        }
                        return None;
                    }
                }
            }
        }
    }

    /// Returns None on success and a MismatchCause on failure.
    /// Unlike check_data_symbol, this function takes the addresses of *pointers to* possible data symbols,
    /// not the symbols themselves.
    fn check_data_symbol_ptr(
        &self,
        original_addr_ptr: u32,
        decomp_addr_ptr: u32,
    ) -> Option<MismatchCause> {
        // if it's a data symbol, it should be in the GOT
        let original_addr = self.original.got().get(original_addr_ptr)?;
        let decomp_addr = self.decomp.got().get(decomp_addr_ptr)?;
        self.check_data_symbol(original_addr, decomp_addr)
    }

    /// Check if access to a data symbol matches in origianl and decomp.
    /// The addresses passed in should NOT contain the address base.
    ///
    /// Returns None on success and a MismatchCause on failure.
    fn check_data_symbol(
        &self,
        original_access_addr: u32,
        decomp_actual_access_addr: u32,
    ) -> Option<MismatchCause> {
        // find the data symbol corresponding to the access, return None
        // if the access is not a listed data symbol
        let (data_symbol, internal_offset) =
            self.data_symbols.get_by_offset(original_access_addr)?;
        // find the data symbol in the decomp ELF, return None
        // if the data symbol isn't defined at all (unimplemented data reference is not checked yet)
        let decomp_expected_symbol = self.decomp.get_symbols_by_name(&data_symbol.name);
        let Some(one_of_expected_symbols) = decomp_expected_symbol.first() else {
            return None;
        };

        // since DS are not tracked by TU yet, we only check the address. This means check could
        // pass if you are referencing a wrong data symbol of the same name in a different TU
        // (say you are supposed to define a private `sSomeData` in the same TU as the function,
        // but you calls another public `sSomeData` from another header/TU.)

        for expected_symbol in &decomp_expected_symbol {
            let decomp_expected_access_addr = expected_symbol.st_value as u32 + internal_offset;
            if decomp_actual_access_addr == decomp_expected_access_addr {
                return None;
            }
        }
        let actual_symbol_name = match decomp_actual_access_addr.checked_sub(internal_offset) {
            Some(addr) => {
                let symbols = self.decomp.get_symbols_by_addr(addr);
                if symbols.is_empty() {
                    "<bad decomp data symbol reference>".to_string()
                } else {
                    symbols
                        .iter()
                        .map(|z| self.decomp.strtab().get(z.st_name))
                        .join(", ")
                }
            }
            None => "<bad underflown decomp data symbol reference>".to_string(),
        };
        Some(MismatchCause::DataReference(ReferenceDiff {
            referenced_symbol: data_symbol.offset,
            expected_ref_in_decomp: Some(one_of_expected_symbols.st_value as u32 + internal_offset),
            actual_ref_in_decomp: decomp_actual_access_addr,
            expected_symbol_name: data_symbol.name.to_string(),
            actual_symbol_name,
            expected_translation_unit: None,
            actual_translation_unit: None, // TODO: can provide once ds are tracked by TU
            extra_comment: None,
        }))
    }
}

fn make_mismatch(
    i1: &cs::Insn,
    i2: &cs::Insn,
    cause: MismatchCause,
) -> cu::Result<Option<Mismatch>> {
    Ok(Some(Mismatch {
        addr_orig: i1.address() as u32,
        addr_decomp: i2.address() as u32,
        cause,
    }))
}
