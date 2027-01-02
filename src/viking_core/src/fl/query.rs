use std::path::Path;

use colored::Colorize;
use cu::pre::*;

use crate::config::Config;
use crate::elf;
use crate::fl;
use crate::ui;

impl fl::FileList {
    /// Select a single symbol that exists both in the ELF and the file list, interactively resolve
    /// if needed.
    ///
    /// This does not fuzzy-match the file list - the file list must list the exact demangled name
    /// of the symbol for it to be eligible for selection.
    ///
    /// If candidates are available from multiple TUs, `translation_unit_hint` is used to resolve
    /// them.
    pub fn interactive_select_elf_symbol<'e, E: elf::StableDeref>(
        &self,
        query: &str,
        config: &Config,
        decomp: &'e elf::ElfInfo<E>,
        translation_unit_hint: Option<&str>,
    ) -> cu::Result<(fl::Info, &'e elf::Sym)> {
        let functions = self.info_list().filter_by_elf_syms(&decomp);
        let candidates = functions.find_fuzzy(query, true /* prefer exact */);
        cu::debug!(
            "found {} candidate symbols with query {:?}",
            candidates.len(),
            query
        );

        // filter by translation unit first
        let info = if let Some(hint) = translation_unit_hint {
            cu::debug!("filtering candidates with translation_unit_hint: {hint:?}");
            let candidates = candidates.filter(|info| {
                let Some(object) = self.object_from_info(info) else {
                    return false;
                };
                object.name.contains(hint)
            });
            cu::debug!("{} candidates after filtering by TU", candidates.len());
            self.interactive_select(
                query,
                &candidates,
                &format!("functions that exist in both the file list and the decomp elf (translation unit hint = {})",
                    hint.dimmed()
                ),
            )?
        } else {
            self.interactive_select(
                query,
                &candidates,
                "functions that exist in both the file list and the decomp elf",
            )?
        };

        // match the selected with an ELF symbol
        let syms = {
            let mut matched_syms = vec![];
            for name in info.names() {
                let syms = decomp.get_symbols_by_name(name);
                matched_syms.extend(syms);
            }
            decomp.dedupe_symbols(&mut matched_syms);
            matched_syms
        };
        let sym = cu::check!(
            syms.first(),
            "unexpected: should find the symbol since functions were filtered"
        )?;
        // if only one symbol matched, just use that regardless of if it is defined in the correct
        // TU
        if syms.len() == 1 {
            return Ok((info, sym));
        }

        // try to resolve the symbol in the TU that was selected
        let object = cu::check!(
            self.object_from_info(&info),
            "unexpected: the symbol found at 0x{:x} in the file list is not defined in the object list",
            info.offset
        )?;
        let expected_unit_name = config.repo.root_path.join(&object.name).normalize()?;

        // because we deduped the symbols at the same address, each symbol
        // in syms must be in distinct TUs, because the symbols in each TU must
        // have unique names.
        let sym_matching_tu = {
            let mut out = None;
            for z in &syms {
                let Some(unit) = decomp.get_symbol_translation_unit(z) else {
                    continue;
                };
                if Path::new(unit.source).normalize()? == expected_unit_name {
                    out = Some(*sym);
                    break;
                }
            }
            if out.is_none()
                && let Some(hint) = translation_unit_hint
            {
                let mut matching_hint = vec![];
                for z in &syms {
                    let Some(unit) = decomp.get_symbol_translation_unit(z) else {
                        continue;
                    };
                    if unit.source.contains(hint) {
                        matching_hint.push(*sym);
                    }
                }
                match matching_hint.len() {
                    0 => {
                        cu::bail!(
                            "did not match any symbol using provided translation unit hint: '{hint}'"
                        )
                    }
                    1 => {
                        out = Some(matching_hint[0]);
                    }
                    more => {
                        cu::bail!(
                            "the provided translation unit hint '{hint}' matched more than 1 symbol ({more} symbols); please be more specific"
                        );
                    }
                }
            }
            out
        };

        if let Some(sym) = sym_matching_tu {
            return Ok((info, sym));
        }

        let prompt = "please select the translation unit to use";
        let prompt_detail = format!(
            "the {} claims {} is in {}\nbut only the following TUs contain the symbol in the {}",
            "file list".red(),
            ui::SymbolNameFormat::new(info.name()),
            object.name.green(),
            "decomp elf".red()
        );
        let sym = ui::interactive_select(&prompt, Some(&prompt_detail), &syms, |z| {
            match decomp.get_symbol_translation_unit(z) {
                None => "<unknown translation unit>".red().to_string(),
                Some(unit) => {
                    let rel_path = Path::new(unit.source).try_to_rel_from(&config.repo.root_path);
                    rel_path.to_string_lossy().into_owned()
                }
            }
        })?;

        Ok((info, sym))
    }

    /// Interactively select a symbol from a list of candidates within the file list.
    ///
    /// `query` is the user's input query, and `description` is a description of where the
    /// candidates came from. Both are displayed to the user.
    pub fn interactive_select(
        &self,
        query: &str,
        candidates: &[fl::Info],
        description: &str,
    ) -> cu::Result<fl::Info> {
        // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/ui.rs#L71
        if candidates.is_empty() {
            cu::bail!("no match for {query:?} in {}", description.red());
        }
        let match_word = if candidates.len() == 1 {
            "match"
        } else {
            "matches"
        };
        let prompt = format!(
            "{} is ambiguous in {} (found {} {match_word}); did you mean:",
            query.dimmed(),
            description.red(),
            candidates.len()
        );
        let selected = ui::interactive_select(&prompt, None, candidates, |info| {
            match self.object_from_info(info) {
                Some(object) => ui::SymbolNameFormat::new(info.name()).file(&object.name),
                None => ui::SymbolNameFormat::new(info.name()),
            }
            .color(false)
            .dim(true)
            // rust can't infer lifetime properly, format it to string
            .to_string()
        })?;
        Ok(selected.clone())
    }
}
