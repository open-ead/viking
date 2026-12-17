// the unused-parameter and unused-macro shouldn't matter but just in case
const WRAP_BEGIN: &str = "\
#pragma clang diagnostic push
#pragma clang diagnostic ignored \"-Wunused\"
#pragma clang diagnostic ignored \"-Wunused-parameter\"
#pragma clang diagnostic ignored \"-Wunused-macros\"
";
const POP: &str = "#pragma clang diagnostic pop\n";

/// Wrap the source code with clang diagnostic pragma
/// that suppresses unused-* warnings in the source (`-Wunused`, which does not
/// include `-Wunused-parameter` and `-Wunused-macros`, so those are added separately)
///
/// Bad `diagnostic push`/`pop` pragmas in the source (either `#pragma` or `_Pragma`,
/// `clang` or `GCC`) are fixed so they don't mess up the stack:
/// - A `pop` without a matching `push` in the source is removed, so it does
///   not pop the wrapper
/// - A `push` without a matching `pop` is popped at the end, before the wrapper is popped
pub fn wrap_no_unused(source: &str) -> String {
    let mut out = String::with_capacity(source.len() + WRAP_BEGIN.len() + POP.len() * 2);
    out.push_str(WRAP_BEGIN);

    let mut depth = 0usize;
    let mut copied = 0;
    for (start, end, op) in find_diagnostic_ops(source) {
        match op {
            DiagnosticOp::Push => depth += 1,
            DiagnosticOp::Pop if depth > 0 => depth -= 1,
            DiagnosticOp::Pop => {
                // unmatched, remove it
                out.push_str(&source[copied..start]);
                copied = end;
            }
        }
    }
    out.push_str(&source[copied..]);

    if !out.ends_with('\n') {
        out.push('\n');
    }
    for _ in 0..depth {
        out.push_str(POP);
    }
    out.push_str(POP);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiagnosticOp {
    Push,
    Pop,
}

/// Find all `diagnostic push`/`pop` pragmas in the source, not including those
/// in comments and literals. Returns the byte range and the op, in order.
///
/// For a `#pragma` directive, the range is the directive (not including the newline at the end).
/// For a `_Pragma`, the range is the `_Pragma(...)` expression
fn find_diagnostic_ops(source: &str) -> Vec<(usize, usize, DiagnosticOp)> {
    let b = source.as_bytes();
    let is_ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut ops = Vec::new();
    let mut i = 0;
    // if there is only whitespace (or comments) from the start of the line to i
    let mut line_start = true;
    while i < b.len() {
        match b[i] {
            b'\n' => {
                line_start = true;
                i += 1;
            }
            b' ' | b'\t' | b'\r' | b'\x0b' | b'\x0c' => i += 1,
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = match source[i + 2..].find("*/") {
                    Some(j) => i + 2 + j + 2,
                    None => b.len(),
                };
            }
            b'#' if line_start => {
                let end = directive_end(source, i);
                if let Some(op) = diagnostic_op(source[i + 1..end].split_whitespace(), true) {
                    ops.push((i, end, op));
                }
                i = end;
                line_start = false;
            }
            b'_' if source[i..].starts_with("_Pragma")
                && (i == 0 || !is_ident(b[i - 1]))
                && !b.get(i + 7).is_some_and(|c| is_ident(*c)) =>
            {
                line_start = false;
                match parse_pragma_operator(source, i + 7) {
                    Some((end, content)) => {
                        if let Some(op) = diagnostic_op(content.split_whitespace(), false) {
                            ops.push((i, end, op));
                        }
                        i = end;
                    }
                    None => i += 7,
                }
            }
            b'"' => {
                line_start = false;
                i = skip_quoted(b, i);
            }
            b'\'' => {
                line_start = false;
                // digit separator (like `1'000`) is not a char literal
                let mut word_start = i;
                while word_start > 0 && is_ident(b[word_start - 1]) {
                    word_start -= 1;
                }
                if word_start < i && b[word_start].is_ascii_digit() {
                    i += 1;
                } else {
                    i = skip_quoted(b, i);
                }
            }
            _ => {
                line_start = false;
                i += 1;
            }
        }
    }
    ops
}

/// End of the directive starting at `start` (the position of the `\n`, or end of input),
/// including lines continued with `\`
fn directive_end(source: &str, start: usize) -> usize {
    let mut pos = start;
    loop {
        match source[pos..].find('\n') {
            None => return source.len(),
            Some(j) => {
                let nl = pos + j;
                if !source[..nl]
                    .trim_end_matches(['\r', ' ', '\t'])
                    .ends_with('\\')
                {
                    return nl;
                }
                pos = nl + 1;
            }
        }
    }
}

/// Parse `( "..." )` after `_Pragma` at `pos`. Returns the end of the `)` and
/// the content of the string literal (escapes are kept as-is)
fn parse_pragma_operator(source: &str, pos: usize) -> Option<(usize, &str)> {
    let rest = &source[pos..];
    let after_open = rest.trim_start().strip_prefix('(')?;
    let after_open = after_open.trim_start();
    // L"..." etc. are allowed by the standard but nobody does that
    let literal = after_open.strip_prefix('"')?;
    let literal_start = source.len() - literal.len();
    let literal_end = skip_quoted(source.as_bytes(), literal_start - 1);
    if source.as_bytes().get(literal_end - 1) != Some(&b'"') {
        return None;
    }
    let content = &source[literal_start..literal_end - 1];
    let after_close = source[literal_end..].trim_start().strip_prefix(')')?;
    Some((source.len() - after_close.len(), content))
}

/// Skip a string or char literal starting at the quote at `start`,
/// returning the position after the closing quote (literals do not span lines)
fn skip_quoted(b: &[u8], start: usize) -> usize {
    let quote = b[start];
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\n' => return i,
            b'\\' => i += 2,
            c if c == quote => return i + 1,
            _ => i += 1,
        }
    }
    b.len()
}

/// Check the tokens of a pragma (after the `#`, if `directive`) is `diagnostic push`/`pop`
fn diagnostic_op<'a>(
    mut tokens: impl Iterator<Item = &'a str>,
    directive: bool,
) -> Option<DiagnosticOp> {
    if directive && tokens.next()? != "pragma" {
        return None;
    }
    if !matches!(tokens.next()?, "clang" | "GCC") || tokens.next()? != "diagnostic" {
        return None;
    }
    match tokens.next()? {
        "push" => Some(DiagnosticOp::Push),
        "pop" => Some(DiagnosticOp::Pop),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(inner: &str) -> String {
        format!("{WRAP_BEGIN}{inner}{POP}")
    }

    #[test]
    fn test_wrap_simple() {
        assert_eq!(wrap_no_unused("int x;\n"), wrapped("int x;\n"));
        // newline is added at the end
        assert_eq!(wrap_no_unused("int x;"), wrapped("int x;\n"));
        assert_eq!(wrap_no_unused(""), wrapped(""));
    }

    #[test]
    fn test_wrap_balanced() {
        let code = "\
#pragma clang diagnostic push
#pragma clang diagnostic ignored \"-Wfoo\"
int x;
#  pragma GCC diagnostic push
_Pragma(\"clang diagnostic pop\")
#pragma clang diagnostic pop
";
        assert_eq!(wrap_no_unused(code), wrapped(code));
    }

    #[test]
    fn test_wrap_unmatched_pop() {
        let code = "\
int a;
#pragma clang diagnostic pop
#pragma clang diagnostic push
int b; _Pragma ( \"GCC diagnostic pop\" ) int c;
#pragma GCC diagnostic pop // comment
#pragma clang diagnostic pop \\
    continued
int d;
";
        assert_eq!(
            wrap_no_unused(code),
            wrapped(
                "\
int a;

#pragma clang diagnostic push
int b; _Pragma ( \"GCC diagnostic pop\" ) int c;


int d;
"
            )
        );
    }

    #[test]
    fn test_wrap_unmatched_push() {
        let code = "\
#pragma clang diagnostic push
#pragma GCC diagnostic push
#pragma clang diagnostic pop
int a;";
        assert_eq!(wrap_no_unused(code), wrapped(&format!("{code}\n{POP}")));
    }

    #[test]
    fn test_wrap_ignored() {
        // not pragmas: in comments, strings, other pragmas, not at line start
        let code = "\
// #pragma clang diagnostic pop
/* #pragma clang diagnostic pop
#pragma clang diagnostic pop */
const char* s = \"#pragma clang diagnostic pop\";
const char* t = \"_Pragma(\\\"clang diagnostic pop\\\")\";
char c = '\"'; int n = 1'000;
#pragma clang diagnostic ignored \"-Wpop\"
#pragma pop_macro(\"X\")
int x; # pragma clang diagnostic pop
my_Pragma(\"clang diagnostic pop\")
";
        assert_eq!(wrap_no_unused(code), wrapped(code));
    }
}
