use std::ops::Range;


/// A non-empty tree that is a balanced lexical scope (`(` and `)`, `{` and `}`, or `[` and `])
pub struct LexicalTree<'a> {
    /// Start byte position (inclusive), including the starting open symbol if any,
    /// relative to the parent
    offset: usize,
    /// Bytes of the whole tree
    size: usize,
    /// Inner nodes, sorted by start, non-overlapping
    node: Node<'a>,
    /// Whitespace requirement at the beginning
    begin_ws: Whitespace,
    /// Whitespace requirement at the end
    end_ws: Whitespace,
}

enum Node<'a> {
    Text(&'a str),
    Children(
        Vec<LexicalTree<'a>>
    )
}
struct Children<'a> {
    /// Inner nodes
    nodes: Vec<LexicalTree<'a>>,
}

/// Whitespace information
enum Whitespace {
    None,
    Space,
    Newline,
}
impl<'a> LexicalTree<'a> {
    /// Parse code into lexical tree.
    ///
    /// The whitespace requirement is preserved from the input but indentation is not (may change if
    /// indent is different when re-formatting)
    pub fn new(code: &'a str) -> Self {
        todo!()
    }
}

impl LexicalTree<'_> {
    /// Find the `(start, end)` span that fully contains the input `(start, end)` span.
    /// Start is inclusive and end is exclusive
    ///
    /// If the subtree is empty, it may return any span where `start >= end`
    pub fn span(&self, start: usize, end: usize) -> (usize, usize) {
        todo!()
    }

    /// Get the full code
    pub fn code(&self, indent: usize) -> String {
        todo!()
    }

    /// Get the code with the given spans removed.
    ///
    /// Panics if any range does not fall in subtree boundaries
    pub fn fill_code_with_spans_removed(&self, code: &mut String, spans: &[(usize, usize)], indent: usize) {
        todo!()
    }

    /// Remove a span of subtree
    ///
    /// Panics if the range does not fall in subtree boundaries
    pub fn remove(&mut self, start: usize, end: usize) {
    }

    /// Size of the tree in bytes
    ///
    /// Note there is no non-empty: existence of the tree represents a non-empty span
    pub fn len(&self) -> usize {
        self.size
    }

    /// Get the size of the smallest subtree
    pub fn min_subtree_len(&self) -> usize {
        match &self.node {
            Node::Text(x) => x.len(),
            Node::Children(children) => {
                // unwrap: tree is non-empty
                children.iter().map(|x| x.min_subtree_len()).min().unwrap()
            }
        }
    }
}
