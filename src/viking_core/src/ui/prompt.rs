use std::fmt::Display;

use colored::Colorize;
use cu::pre::*;
use inquire::error::InquireResult;
use inquire::{Confirm, InquireError, Select};

use crate::ui;

/// Show an interactive selection prompt. `options` must contain one or more choices.
/// No prompt is shown if there is only one choice.
pub fn interactive_select<'a, T, D: Display, FnFormat: for<'b> Fn(&'b T) -> D>(
    prompt: &str,
    prompt_detail: Option<&str>,
    options: &'a [T],
    fn_format: FnFormat,
) -> cu::Result<&'a T> {
    // REFERENCE=https://github.com/open-ead/viking/blob/e0eae2f7f403befec6b60cb615f6680a6937d0c9/viking/src/ui.rs#L71
    match options {
        [] => {
            cu::bail!("unexpected: interactive_select requires at least 1 option");
        }
        [_only_match] => return Ok(&options[0]),
        _ => {}
    }
    if !ui::is_interactive() {
        cu::bail!("User interaction required");
    }
    ui::clear_terminal();

    let formatted_options = options
        .iter()
        .map(|item| {
            let formatted = fn_format(item);
            // each item is indented by 4 and wrapped, as the selection cursor is 2-char wide "> "
            // trim so that the first line is unindented and prepended with an item indicator
            // the result is something like
            // ? please select one:
            // > • item that is very very long
            //     wrapped
            //   • item that is very very long
            //     wrapped
            let indented = ui::wrap(&formatted, "    ").to_string();
            format!("• {}", indented.trim())
        })
        .collect();

    let term_size = cu::check!(
        crossterm::terminal::size(),
        "failed to determine terminal size"
    )?;
    let prompt = format_prompt(prompt, prompt_detail);
    let result = Select::new(prompt.trim(), formatted_options)
        .with_starting_cursor(0)
        .with_page_size(term_size.1 as usize / 2)
        .raw_prompt();
    let selected = map_inquire_result(result)?;
    Ok(&options[selected.index])
}

/// Show a confirmation prompt. `Ok(())` means the user chose to proceed
///
/// ```text
/// {prompt} (Y/n)
/// [{help}]
/// ```
pub fn confirm(
    prompt: &str,
    prompt_detail: Option<&str>,
    default_value: bool,
    help: Option<&str>,
) -> cu::Result<()> {
    if !ui::is_interactive() {
        cu::bail!("user interaction required");
    }
    let prompt = format_prompt(prompt, prompt_detail);
    let mut confirm = Confirm::new(prompt.trim()).with_default(default_value);
    if let Some(help) = help {
        confirm = confirm.with_help_message(help);
    }
    if !map_inquire_result(confirm.prompt())? {
        cu::bail!("operation cancelled by the user");
    }
    Ok(())
}

fn format_prompt(prompt: &str, prompt_detail: Option<&str>) -> String {
    match prompt_detail {
        None => format!("{}", ui::wrap(prompt, "").to_string().bold()),
        Some(detail) => {
            format!(
                "{}\n{}\n  :",
                ui::wrap(prompt, "").to_string().bold(),
                ui::wrap(detail, "  |  ")
            )
        }
    }
}

fn map_inquire_result<T>(r: InquireResult<T>) -> cu::Result<T> {
    let e = match r {
        Ok(x) => return Ok(x),
        Err(e) => e,
    };
    match e {
        InquireError::NotTTY => cu::bail!("user interaction required"),
        InquireError::InvalidConfiguration(cause) => {
            cu::bail!("unexpected: invalid inquire prompt configuration: {cause}")
        }
        InquireError::IO(e) => cu::rethrow!(e, "io error when showing interactive prompt"),
        InquireError::OperationCanceled | InquireError::OperationInterrupted => {
            cu::bail!("operation cancelled by the user")
        }
        InquireError::Custom(e) => {
            cu::bail!("error when showing interactive prompt: {e}")
        }
    }
}
