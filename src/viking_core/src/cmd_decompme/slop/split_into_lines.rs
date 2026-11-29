/// Split context into lines. Returns Vec<(start, end)>
/// where context[start..end] gives the line's content
///
/// Each line includes its trailing newline (if any), so removing a
/// range removes the whole line. Lines that are empty or only contain
/// whitespace are skipped, since there is nothing to reduce.
///
/// The output is sorted, and does not overlap, but is not contiguous
/// if blank lines are skipped
pub fn split_into_lines(context: &str) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut offset = 0;
    for line in context.split_inclusive('\n') {
        let start = offset;
        let end = offset + line.len();
        offset = end;
        if !line.trim().is_empty() {
            lines.push((start, end));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines_of(context: &str) -> Vec<&str> {
        split_into_lines(context)
            .into_iter()
            .map(|(s, e)| &context[s..e])
            .collect()
    }

    #[test]
    fn test_split_into_lines() {
        assert_eq!(
            lines_of("int a;\n\n  \nvoid f() {\r\n}\nint z;"),
            vec!["int a;\n", "void f() {\r\n", "}\n", "int z;"]
        );
        assert!(lines_of("").is_empty());
        assert!(lines_of("\n\n").is_empty());
    }
}
