/// Split chunks into top-level lexical chunks. Returns Vec<(start, end)>
/// where context[start..end] gives the chunk's content
///
/// Each chunk is either:
/// - A full line that is not in any lexical scope (inside any `{}`)
/// - A range of lines where:
///   - The first line contains an opening of a lexical scope `{`
///   - The last line contains an closing of a lexical scope `}`,
///     and the brace depth is back to 0 at the end of that line
///     (so `}` and `};` both end the chunk, but `} foo {` does not).
/// - A preprocessor directive at the top level, including any lines
///   continued with a trailing `\`
///
/// Each chunk includes the trailing newline of its last line (if any).
/// Braces inside string/char literals and comments are ignored.
/// Unbalanced `}` at the top level are ignored, and an unterminated
/// scope extends to the end of the input.
///
/// The output should be sorted, and cannot overlap, but does not need to
/// be contiguous
pub fn split_into_chunks(context: &str) -> Vec<(usize, usize)> {
    enum State {
        /// Not inside any chunk that spans multiple lines
        Idle,
        /// Inside a top-level preprocessor directive continued with `\`
        Directive { start: usize },
        /// Inside a lexical scope that started at `start`
        Scope { start: usize },
    }

    let mut chunks = Vec::new();
    let mut scanner = BraceScanner::default();
    let mut state = State::Idle;
    let mut offset = 0;

    for line in context.split_inclusive('\n') {
        let start = offset;
        let end = offset + line.len();
        offset = end;

        state = match state {
            State::Idle => {
                if !scanner.in_block_comment && line.trim_start().starts_with('#') {
                    if is_continued_line(line) {
                        State::Directive { start }
                    } else {
                        chunks.push((start, end));
                        State::Idle
                    }
                } else {
                    scanner.scan_line(line);
                    if scanner.depth > 0 {
                        State::Scope { start }
                    } else {
                        chunks.push((start, end));
                        State::Idle
                    }
                }
            }
            State::Directive { start } => {
                if is_continued_line(line) {
                    State::Directive { start }
                } else {
                    chunks.push((start, end));
                    State::Idle
                }
            }
            State::Scope { start } => {
                scanner.scan_line(line);
                if scanner.depth > 0 {
                    State::Scope { start }
                } else {
                    chunks.push((start, end));
                    State::Idle
                }
            }
        };
    }

    // unterminated chunk extends to end of input
    match state {
        State::Idle => {}
        State::Directive { start } | State::Scope { start } => chunks.push((start, context.len())),
    }

    chunks
}

// place all helpers needed for split_into_chunks below

/// Check if the line ends with a `\` line continuation
fn is_continued_line(line: &str) -> bool {
    line.trim_end().ends_with('\\')
}

/// Tracks the `{}` nesting depth across lines, ignoring braces
/// in string/char literals and comments
#[derive(Default)]
struct BraceScanner {
    depth: usize,
    /// If currently inside a `/* */` comment (which can span lines)
    in_block_comment: bool,
}

impl BraceScanner {
    fn scan_line(&mut self, line: &str) {
        let mut chars = line.chars().peekable();
        let mut prev = '\0';
        while let Some(c) = chars.next() {
            if self.in_block_comment {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    self.in_block_comment = false;
                    prev = ' ';
                } else {
                    prev = c;
                }
                continue;
            }
            match c {
                '/' if chars.peek() == Some(&'/') => return,
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    self.in_block_comment = true;
                }
                // C++14 digit separator, like 1'000
                '\'' if prev.is_ascii_alphanumeric() => {}
                '"' | '\'' => {
                    // skip the literal (literals don't span lines)
                    while let Some(d) = chars.next() {
                        if d == '\\' {
                            chars.next();
                        } else if d == c {
                            break;
                        }
                    }
                }
                '{' => self.depth += 1,
                '}' => self.depth = self.depth.saturating_sub(1),
                _ => {}
            }
            prev = c;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks_of(context: &str) -> Vec<&str> {
        split_into_chunks(context)
            .into_iter()
            .map(|(s, e)| &context[s..e])
            .collect()
    }

    #[test]
    fn test_split_into_chunks() {
        let context = "\
#include <foo.h>
#define BAR(x) \\
    { x; }
int a;
struct S {
int x;
void f() { if (x) { return; } }
};
const char* s = \"{\";
char c = '{';
void g() {
const char* t = \"}\";
}
void h() {} int i;
namespace n {
} void k() {
}
int z;";
        assert_eq!(
            chunks_of(context),
            vec![
                "#include <foo.h>\n",
                "#define BAR(x) \\\n    { x; }\n",
                "int a;\n",
                "struct S {\nint x;\nvoid f() { if (x) { return; } }\n};\n",
                "const char* s = \"{\";\n",
                "char c = '{';\n",
                "void g() {\nconst char* t = \"}\";\n}\n",
                "void h() {} int i;\n",
                "namespace n {\n} void k() {\n}\n",
                "int z;",
            ]
        );
    }

    #[test]
    fn test_split_into_chunks_unterminated() {
        assert_eq!(
            chunks_of("int a;\nvoid f() {\nint x;\n"),
            vec!["int a;\n", "void f() {\nint x;\n"]
        );
        assert_eq!(chunks_of("}\nint a;\n"), vec!["}\n", "int a;\n"]);
        assert!(chunks_of("").is_empty());
    }
}
