use std::borrow::Cow;

use cu::pre::*;
use json::value::RawValue;
use json_compilation_db::Entry as CompDbEntry;

/// Find the entry for `source_file` in the content of a compile_commands.json,
/// without fully parsing every entry.
///
/// Each entry only has its `file` field decoded. All other fields are kept
/// as raw JSON slices of the input (no decoding), and are only parsed for
/// the entry that matches. If multiple entries match, the first one is returned.
///
/// The `file` field is compared to `source_file` as-is, so `source_file` should
/// be in the same form as the database (usually absolute).
pub fn load_compdb_fast(compdb_content: &str, source_file: &str) -> cu::Result<CompDbEntry> {
    let entries: Vec<LazyEntry> = cu::check!(
        json::parse(compdb_content),
        "failed to parse compilation database"
    )?;
    let found = cu::check!(
        entries.into_iter().find(|e| e.file == source_file),
        "compile_commands.json does not contain file '{source_file}'",
    )?;
    found.into_entry()
}

/// An entry with only the `file` field parsed. Everything else is raw JSON.
#[derive(Deserialize, Serialize)]
struct LazyEntry<'a> {
    #[serde(borrow)]
    file: Cow<'a, str>,
    #[serde(borrow)]
    directory: &'a RawValue,
    #[serde(borrow, default, skip_serializing_if = "Option::is_none")]
    command: Option<&'a RawValue>,
    #[serde(borrow, default, skip_serializing_if = "Option::is_none")]
    arguments: Option<&'a RawValue>,
    #[serde(borrow, default, skip_serializing_if = "Option::is_none")]
    output: Option<&'a RawValue>,
}

impl LazyEntry<'_> {
    fn into_entry(self) -> cu::Result<CompDbEntry> {
        // Fully parse the entry with json_compilation_db's parser,
        // by serializing the raw fields back to JSON and parsing that
        json::parse(&json::stringify(&self)?)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const COMPDB: &str = r#"[
        { "directory": "/build", "command": "clang++ -c \"a b.cpp\" -o a.o", "file": "/src/a.cpp", "output": "a.o" },
        { "directory": "/build", "arguments": ["clang++", "-c", "b.cpp"], "file": "/src/b.cpp" },
        { "directory": "/build", "command": "clang++ -c b2.cpp", "file": "/src/b.cpp" },
        { "directory": "/build", "command": "clang++ -c c.cpp", "file": "/src/c.cpp" }
    ]"#;

    #[test]
    fn test_find_entry_with_command() {
        let entry = load_compdb_fast(COMPDB, "/src/a.cpp").unwrap();
        assert_eq!(entry.file, PathBuf::from("/src/a.cpp"));
        assert_eq!(entry.directory, PathBuf::from("/build"));
        assert_eq!(
            entry.arguments,
            vec!["clang++", "-c", "a b.cpp", "-o", "a.o"]
        );
        assert_eq!(entry.output, Some(PathBuf::from("a.o")));
    }

    #[test]
    fn test_find_first_entry_with_arguments() {
        let entry = load_compdb_fast(COMPDB, "/src/b.cpp").unwrap();
        assert_eq!(entry.arguments, vec!["clang++", "-c", "b.cpp"]);
        assert_eq!(entry.output, None);
    }

    #[test]
    fn test_not_found_or_invalid() {
        assert!(load_compdb_fast("[]", "/src/a.cpp").is_err());
        assert!(load_compdb_fast(COMPDB, "/src/d.cpp").is_err());
        assert!(load_compdb_fast("[] x", "/src/a.cpp").is_err());
        let both =
            r#"[{ "directory": "/", "file": "/a.cpp", "command": "cc", "arguments": ["cc"] }]"#;
        assert!(load_compdb_fast(both, "/a.cpp").is_err());
    }
}
