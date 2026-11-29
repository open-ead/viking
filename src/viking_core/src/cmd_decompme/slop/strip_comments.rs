/// Remove `//` and `/* */` comments, skipping over string and char literals.
///
/// A block comment becomes a single space (or a newline if it spanned lines),
/// so tokens on either side of it are not joined together.
pub fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                // copy the literal verbatim, so comment markers inside it are kept
                out.push(c);
                while let Some(d) = chars.next() {
                    out.push(d);
                    if d == '\\' {
                        if let Some(escaped) = chars.next() {
                            out.push(escaped);
                        }
                    } else if d == c || d == '\n' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                // line comment: drop everything up to the newline
                for d in chars.by_ref() {
                    if d == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = '\0';
                let mut spans_lines = false;
                for d in chars.by_ref() {
                    if prev == '*' && d == '/' {
                        break;
                    }
                    spans_lines |= d == '\n';
                    prev = d;
                }
                out.push(if spans_lines { '\n' } else { ' ' });
            }
            _ => out.push(c),
        }
    }
    out
}
