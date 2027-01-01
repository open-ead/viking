use std::io::IsTerminal;

/// Wrap the input T using terminal width, indent each line with a prefix
///
/// Lines are broken at whitespace. A word is only split if it's longer than a whole line.
///
/// Currently it treats each unicode character as 1 (i.e. No CJK/emoji support).
/// Color escapes have no width, and colors in the input don't leak to the prefix. If stdout is not a terminal, lines are only indented.
pub struct WrapTerminalIndent<'a, T: std::fmt::Display>(pub T, pub &'a str);
impl<'a, T: std::fmt::Display> std::fmt::Display for WrapTerminalIndent<'a, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let width = if std::io::stdout().is_terminal() {
            crossterm::terminal::size().ok().map(|(c, _)| c as usize)
        } else {
            None // not a terminal
        };
        let width = width.unwrap_or(usize::MAX);
        write_wrapped(f, &self.0.to_string(), self.1, width)
    }
}

const RESET: &str = "\x1b[0m";

fn write_wrapped(
    out: &mut impl std::fmt::Write,
    text: &str,
    prefix: &str,
    width: usize,
) -> std::fmt::Result {
    let mut in_escape = false;
    let prefix_width: usize = prefix.chars().map(|c| char_width(c, &mut in_escape)).sum();
    // always fit at least one character, even if the prefix is too wide
    let width = width.saturating_sub(prefix_width).max(1);

    // color escapes in effect at the current position
    let mut active = String::new();
    let mut escape = String::new();
    for (i, line) in text.lines().enumerate() {
        if i > 0 {
            out.write_char('\n')?;
        }
        write!(out, "{prefix}{active}")?;
        let mut column = 0;
        let mut in_escape = false;
        let mut in_word = false;
        for (pos, c) in line.char_indices() {
            let w = char_width(c, &mut in_escape);
            let mut needed = w;
            if w > 0 {
                let is_space = c.is_whitespace();
                if is_space && column >= width {
                    in_word = false;
                    continue; // the line will break here, so the space is not needed
                }
                if !is_space && !in_word {
                    // move the whole word to the next line, if it fits there
                    let word = word_width(&line[pos..]);
                    if word <= width {
                        needed = word;
                    }
                }
                in_word = !is_space;
            }
            if column + needed > width {
                let reset = if active.is_empty() { "" } else { RESET };
                write!(out, "{reset}\n{prefix}{active}")?;
                column = 0;
            }
            column += w;
            out.write_char(c)?;
            if w == 0 {
                escape.push(c);
                if !in_escape {
                    // escape finished
                    if escape == RESET {
                        active.clear();
                    } else {
                        active.push_str(&escape);
                    }
                    escape.clear();
                }
            }
        }
        if !active.is_empty() {
            out.write_str(RESET)?;
        }
    }
    Ok(())
}

/// Width of the text until the first whitespace
fn word_width(text: &str) -> usize {
    let mut in_escape = false;
    text.chars()
        .take_while(|c| !c.is_whitespace())
        .map(|c| char_width(c, &mut in_escape))
        .sum()
}

/// 0 for characters in a color escape (`ESC [ ... m`), 1 for everything else
fn char_width(c: char, in_escape: &mut bool) -> usize {
    if *in_escape {
        *in_escape = c != 'm';
        0
    } else if c == '\x1b' {
        *in_escape = true;
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(text: &str, prefix: &str, width: usize) -> String {
        let mut out = String::new();
        write_wrapped(&mut out, text, prefix, width).unwrap();
        out
    }

    #[test]
    fn test_wrap() {
        assert_eq!(wrap("", "| ", 5), "");
        assert_eq!(wrap("abc\n\ndef", "| ", usize::MAX), "| abc\n| \n| def");
        assert_eq!(wrap("abc", "| ", 5), "| abc");
        assert_eq!(wrap("abcdefgh", "| ", 5), "| abc\n| def\n| gh");
        // prefix wider than the terminal
        assert_eq!(wrap("ab", "| ", 1), "| a\n| b");
    }

    #[test]
    fn test_wrap_whitespace() {
        // exact fit, the space at the break is dropped
        assert_eq!(wrap("abc def", "| ", 5), "| abc\n| def");
        assert_eq!(wrap("ab cd ef", "| ", 7), "| ab cd\n| ef");
        // the word moves to the next line instead of being split
        assert_eq!(wrap("ab cde", "| ", 7), "| ab \n| cde");
        // only words longer than a line are split
        assert_eq!(wrap("a bcdefgh i", "| ", 7), "| a bcd\n| efgh \n| i");
        // escapes don't count towards the word
        assert_eq!(
            wrap("ab \x1b[34mcde\x1b[0m f", "| ", 7),
            "| ab \x1b[34m\x1b[0m\n| \x1b[34mcde\x1b[0m f"
        );
    }

    #[test]
    fn test_wrap_color() {
        assert_eq!(
            wrap("\x1b[34mabc\x1b[0md", "\x1b[1m|\x1b[0m ", 5),
            "\x1b[1m|\x1b[0m \x1b[34mabc\x1b[0m\n\x1b[1m|\x1b[0m d"
        );
        // color is suspended around the prefix, for both wraps and newlines
        assert_eq!(
            wrap("\x1b[1m\x1b[34mabcd\ne\x1b[0mf", "| ", 5),
            "| \x1b[1m\x1b[34mabc\x1b[0m\n| \x1b[1m\x1b[34md\x1b[0m\n| \x1b[1m\x1b[34me\x1b[0mf"
        );
    }
}
