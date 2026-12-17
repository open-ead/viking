/// A lexical tree of code, where each subtree is a unit that can be removed
/// as a whole without unbalancing the braces (`{` and `}`).
///
/// # Coordinates
/// All positions (`span`, `remove`, etc.) are byte offsets in the tree's own
/// coordinate space, not the input code. A node's size only depends on the node
/// itself (never on its neighbors), so removing a span does not shift the
/// positions of anything before it.
///
/// The coordinate space only counts the text and the braces. Whitespace and
/// indentation added when formatting the code are not counted, see
/// [`len_upperbound`](Self::len_upperbound) for the formatted size.
///
/// Positions are not stored. They are computed by summing the sizes of the
/// preceding siblings while walking the tree, so they never go stale after removal.
pub struct LexicalTree<'a> {
    /// Size of the whole tree in the coordinate space, which is:
    /// - for `Text`, the text bytes
    /// - for `Children`, the sum of children sizes, plus the open and close
    ///   braces if `braced`
    ///
    /// Whitespace is not included
    size: usize,
    /// Whitespace requirement at the beginning, read from the whitespace
    /// right before this node in the input code
    begin_ws: Whitespace,
    /// Whitespace requirement at the end, read from the whitespace right
    /// after this node in the input code.
    end_ws: Whitespace,
    /// Indentation shift of this node when formatting
    shift: Shift,
    node: Node<'a>,
}

/// Indentation shift of a node, relative to the depth of `{}` it is in
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Shift {
    #[default]
    None,
    /// One level less, for labels (`public:`, `case 1:`, `default:`), and a
    /// `{}` block right after a label (like `case 1: { ... }`)
    Label,
    /// One level more for the node and its whole subtree, for the body of
    /// a control statement without braces (like `if (x)\n    foo();`)
    Body,
}
impl Shift {
    const fn apply(self, depth: usize) -> usize {
        match self {
            Self::None => depth,
            Self::Label => depth.saturating_sub(1),
            Self::Body => depth + 1,
        }
    }
}

enum Node<'a> {
    /// Text without any inner scopes, and the indentation (in bytes) of the line
    /// where the text starts in the input code.
    ///
    /// When the text spans multiple lines, the following lines are re-indented to the
    /// formatted depth, keeping their indentation relative to the first line
    Text(&'a str, usize),
    Children(Children<'a>),
}

struct Children<'a> {
    /// Inner nodes. Can be empty (for example, `{}` after everything
    /// inside is removed, or an empty input)
    nodes: Vec<LexicalTree<'a>>,
    /// If the nodes are enclosed in `{}`. `false` for a sequence without braces
    /// (for example, the root or a declaration inside a scope).
    ///
    /// `()` and `[]` are never split (they are kept in `Text`), so `{}` is the only kind of braces.
    ///
    /// The braces are part of this node and cannot be removed without
    /// removing the whole node.
    braced: bool,
    /// Whitespace requirement before the close brace, read from the whitespace
    /// right before the close brace in the input code. Always `None` if
    /// not `braced`
    close_ws: Whitespace,
}

/// Whitespace requirement, read from the input code rather than derived from
/// the syntax:
/// - `None`: no whitespace in the input
/// - `Space`: only spaces/tabs in the input
/// - `Newline`: the whitespace in the input contains a newline
///
/// Higher takes priority: i.e. a Space and Newline joined together becomes a Newline
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Whitespace {
    #[default]
    None,
    Space,
    Newline,
}
impl Whitespace {
    /// Max bytes emitted when formatting this whitespace, where
    /// `indent_bytes` is the indentation of the line after a newline
    const fn len_upperbound(self, indent_bytes: usize) -> usize {
        match self {
            Self::None => 0,
            Self::Space => 1,
            Self::Newline => 1 + indent_bytes,
        }
    }
}

impl Children<'_> {
    /// Start of the first child, given the start of this node
    fn inner_base(&self, base: usize) -> usize {
        if self.braced { base + 1 } else { base }
    }

    /// See [`LexicalTree::span`]. `base` is the start of this node.
    /// Returns `None` if there is no child before `end`
    fn span(&self, base: usize, mut end: usize, window: usize) -> Option<(usize, usize)> {
        // if end is inside a child, search inside that child first
        let mut offset = self.inner_base(base);
        for node in &self.nodes {
            let (cs, ce) = (offset, offset + node.size);
            offset = ce;
            if !(cs < end && end < ce) {
                continue;
            }
            if let Node::Children(children) = &node.node
                && let Some(found) = children.span(cs, end, window)
            {
                return Some(found);
            }
            // nothing in the child before end, move end to the start of the child
            end = cs;
            break;
        }

        // end is now on a boundary of the children, take the siblings
        // backwards from end
        let mut offset = self.inner_base(base);
        let mut last = None; // (index, start of child)
        for (i, node) in self.nodes.iter().enumerate() {
            let ce = offset + node.size;
            if ce > end {
                break;
            }
            if node.size > 0 {
                last = Some((i, offset));
            }
            offset = ce;
        }
        let (last, last_start) = last?;
        let last_node = &self.nodes[last];
        let last_end = last_start + last_node.size;

        if last_node.size > window {
            // too big, search inside it
            if let Node::Children(children) = &last_node.node {
                let inner_end = if children.braced {
                    last_end - 1
                } else {
                    last_end
                };
                if let Some(found) = children.span(last_start, inner_end, window) {
                    return Some(found);
                }
            }
            return Some((last_start, last_end));
        }

        let mut span_start = last_start;
        for node in self.nodes[..last].iter().rev() {
            if last_end - (span_start - node.size) > window {
                break;
            }
            span_start -= node.size;
        }
        Some((span_start, last_end))
    }

    /// Remove `(start, end)`, where `base` is the start of this node.
    fn remove(&mut self, base: usize, start: usize, end: usize) {
        // find a run of siblings that is exactly the span
        let mut first = None;
        let mut offset = self.inner_base(base);
        for (i, node) in self.nodes.iter().enumerate() {
            let (cs, ce) = (offset, offset + node.size);
            offset = ce;
            if cs == start && first.is_none() {
                first = Some(i);
            }
            if let Some(first) = first
                && ce == end
            {
                self.nodes.drain(first..=i);
                return;
            }
            if ce > end {
                break;
            }
        }

        // find a child that contains the span
        let mut offset = self.inner_base(base);
        for node in &mut self.nodes {
            let (cs, ce) = (offset, offset + node.size);
            offset = ce;
            if !(cs <= start && end <= ce) {
                continue;
            }
            match &mut node.node {
                Node::Text(text, _) => {
                    panic!("span ({start}, {end}) partially covers text {text:?}");
                }
                Node::Children(children) => {
                    if children.braced {
                        assert!(
                            start > cs && end < ce,
                            "span ({start}, {end}) partially covers a `{{}}`"
                        );
                    }
                    children.remove(cs, start, end);
                    node.size -= end - start;
                    return;
                }
            }
        }
        panic!("span ({start}, {end}) is not on a subtree boundary");
    }
}

/// Writer for formatting the code, which joins the whitespace requirements
/// between nodes
struct Writer<'s> {
    out: &'s mut String,
    /// Indentation per level of `{}`
    indent: usize,
    /// Whitespace to write before the next text
    pending: Whitespace,
    /// If anything has been written (no whitespace is written at the beginning)
    started: bool,
}
impl Writer<'_> {
    fn add_ws(&mut self, ws: Whitespace) {
        self.pending = self.pending.max(ws);
    }
    fn flush_ws(&mut self, depth: usize) {
        if self.started {
            match self.pending {
                Whitespace::None => {}
                Whitespace::Space => self.out.push(' '),
                Whitespace::Newline => {
                    self.out.push('\n');
                    for _ in 0..self.indent * depth {
                        self.out.push(' ');
                    }
                }
            }
        }
        self.pending = Whitespace::None;
        self.started = true;
    }
    /// Write a text, where `base_indent` is the indentation of the line
    /// where the text starts in the input code (see [`Node::Text`])
    fn write(&mut self, text: &str, base_indent: usize, depth: usize) {
        self.flush_ws(depth);
        // a raw string literal can span lines, its content must not be changed
        if text.contains("R\"") {
            self.out.push_str(text);
            return;
        }
        let mut lines = text.split('\n');
        if let Some(first) = lines.next() {
            self.out.push_str(first);
        }
        for line in lines {
            self.out.push('\n');
            let content = line.trim_start_matches([' ', '\t']);
            let content = content.trim_end_matches('\r');
            if content.is_empty() {
                continue;
            }
            let relative = (line.len() - line.trim_start_matches([' ', '\t']).len())
                .saturating_sub(base_indent);
            for _ in 0..self.indent * depth + relative {
                self.out.push(' ');
            }
            self.out.push_str(content);
        }
    }
    fn write_char(&mut self, c: char, depth: usize) {
        self.flush_ws(depth);
        self.out.push(c);
    }
}

impl<'a> LexicalTree<'a> {
    /// Parse code into lexical tree.
    ///
    /// The whitespace requirement is preserved from the input but indentation is not (may change if
    /// indent is different when re-formatting)
    ///
    /// The tree is split so that removing any subtree is likely to still be valid syntax:
    /// - The root and every `{}` contain items: declarations/statements, preprocessor
    ///   directives, and access labels (`public:`, etc.)
    /// - An item ends at `;`, or at the `}` that closes a `{}` in the item. The `}` does not
    ///   end the item if followed by `;` (included in the item), `,`, `else`, `catch`,
    ///   or `while` (in `do {} while (...);`). Similarly, the body of a control statement
    ///   without `{}` does not end the item if followed by `else` or `while` (after `do`)
    /// - An item contains text and `{}` groups. The text is kept as-is from the input,
    ///   including `()` and `[]` (and anything inside them), which are never split.
    ///   If the text spans multiple lines (like `template <...>\nclass C`), the following
    ///   lines are re-indented, keeping their indentation relative to the first line
    /// - Labels (`public:`, `case 1:`, `default:`, etc.) are items, formatted 1 level less
    ///   than the items around them
    /// - The body of a control statement without `{}` (like `if (x)\n    foo();`) is a
    ///   separate subtree in the item, formatted 1 level more than the head
    /// - Braces in string/char literals, comments, and preprocessor directives are ignored
    ///
    /// The input is expected to be balanced. A stray `}` is kept as text, and an unterminated `{`
    /// is closed at the end of the input.
    pub fn new(code: &'a str) -> Self {
        let mut parser = Parser { code, pos: 0 };
        let (nodes, _) = parser.parse_scope(false);
        Self::new_children(
            Whitespace::None,
            nodes,
            false,
            Whitespace::None,
            Whitespace::None,
        )
    }

    fn new_text(
        begin_ws: Whitespace,
        text: &'a str,
        base_indent: usize,
        end_ws: Whitespace,
    ) -> Self {
        Self {
            size: text.len(),
            begin_ws,
            end_ws,
            shift: Shift::None,
            node: Node::Text(text, base_indent),
        }
    }

    fn new_children(
        begin_ws: Whitespace,
        nodes: Vec<Self>,
        braced: bool,
        close_ws: Whitespace,
        end_ws: Whitespace,
    ) -> Self {
        let braces = if braced { 2 } else { 0 };
        Self {
            size: nodes.iter().map(|x| x.size).sum::<usize>() + braces,
            begin_ws,
            end_ws,
            shift: Shift::None,
            node: Node::Children(Children {
                nodes,
                braced,
                close_ws,
            }),
        }
    }
}

/// Parser state for [`LexicalTree::new`]. Only ASCII characters are special,
/// so the byte positions are always on char boundaries when slicing.
struct Parser<'a> {
    code: &'a str,
    pos: usize,
}

/// Result of [`Parser::parse_braceless_body`]
enum BracelessBody {
    /// Not a body without braces, nothing is parsed
    None,
    /// The head and the body are parsed, and the item ends after the body
    End,
    /// The head and the body are parsed, and the item continues (with `else`
    /// or `while`) at the current position, after the given whitespace
    Continue(Whitespace),
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.code.as_bytes().get(self.pos).copied()
    }

    fn peek_at(&self, pos: usize) -> Option<u8> {
        self.code.as_bytes().get(pos).copied()
    }

    /// Classify the whitespace starting at `pos`, returning the
    /// whitespace and the position after it
    fn whitespace_at(&self, mut pos: usize) -> (Whitespace, usize) {
        let mut ws = Whitespace::None;
        while let Some(c) = self.peek_at(pos) {
            match c {
                b'\n' => ws = Whitespace::Newline,
                b' ' | b'\t' | b'\r' | b'\x0b' | b'\x0c' => ws = ws.max(Whitespace::Space),
                _ => break,
            }
            pos += 1;
        }
        (ws, pos)
    }

    fn skip_ws(&mut self) -> Whitespace {
        let (ws, pos) = self.whitespace_at(self.pos);
        self.pos = pos;
        ws
    }

    /// If there is only whitespace between the start of the line and `pos`
    fn is_line_start(&self, pos: usize) -> bool {
        for c in self.code.as_bytes()[..pos].iter().rev() {
            match c {
                b'\n' => return true,
                b' ' | b'\t' | b'\r' => {}
                _ => return false,
            }
        }
        true
    }

    /// Indentation (in bytes) of the line containing `pos`
    fn line_indent(&self, pos: usize) -> usize {
        let line_start = self.code[..pos].rfind('\n').map_or(0, |i| i + 1);
        let line = &self.code[line_start..];
        line.len() - line.trim_start_matches([' ', '\t']).len()
    }

    /// The identifier/number right before `pos` (for example, `R` in `R"(...)"`)
    fn word_before(&self, pos: usize) -> &'a str {
        let bytes = self.code.as_bytes();
        let mut start = pos;
        while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            start -= 1;
        }
        &self.code[start..pos]
    }

    /// The identifier starting at `pos`
    fn word_at(&self, pos: usize) -> &'a str {
        let bytes = self.code.as_bytes();
        let mut end = pos;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        &self.code[pos..end]
    }

    /// Parse the items in a scope, until the end of input, or (if `closing`)
    /// the `}` that closes the scope, which is not consumed.
    ///
    /// Returns the items and the whitespace before the end
    fn parse_scope(&mut self, closing: bool) -> (Vec<LexicalTree<'a>>, Whitespace) {
        let mut nodes = Vec::new();
        loop {
            let ws = self.skip_ws();
            match self.peek() {
                None => return (nodes, ws),
                Some(b'}') if closing => return (nodes, ws),
                Some(b'#') if self.is_line_start(self.pos) => {
                    let start = self.pos;
                    self.skip_directive();
                    let text = self.code[start..self.pos].trim_end();
                    let (end_ws, _) = self.whitespace_at(start + text.len());
                    let base_indent = self.line_indent(start);
                    nodes.push(LexicalTree::new_text(ws, text, base_indent, end_ws));
                }
                Some(_) => {
                    if let Some(mut item) = self.parse_item(ws, closing) {
                        let after_label = nodes.last().is_some_and(|x| x.shift == Shift::Label);
                        let is_block =
                            matches!(&item.node, Node::Children(Children { braced: true, .. }));
                        if after_label && is_block {
                            // `case 1: {`, the block is at the same level as the label
                            item.shift = Shift::Label;
                        }
                        nodes.push(item);
                    }
                }
            }
        }
    }

    /// Parse an item starting at the current position (not whitespace).
    fn parse_item(&mut self, begin_ws: Whitespace, closing: bool) -> Option<LexicalTree<'a>> {
        let mut children = Vec::new();
        // start of the current text run, and the whitespace before it
        let mut run_start = self.pos;
        let mut run_ws = begin_ws;
        // depth of `()` and `[]` (and any `{}` inside them)
        let mut depth = 0usize;
        let mut is_label = false;

        while let Some(c) = self.peek() {
            match c {
                b'}' if depth == 0 && closing => break,
                b';' if depth == 0 => {
                    self.pos += 1;
                    break;
                }
                b':' if depth == 0
                    && children.is_empty()
                    && self.peek_at(self.pos + 1) != Some(b':')
                    && (self.pos == 0 || self.peek_at(self.pos - 1) != Some(b':'))
                    && self.is_label_start(run_start) =>
                {
                    self.pos += 1;
                    is_label = true;
                    break;
                }
                b'{' if depth == 0 => {
                    self.finish_run(&mut children, run_start, run_ws, self.pos);
                    // whitespace before `{`
                    let text = self.code[run_start..self.pos].trim_end();
                    let group_ws = if text.is_empty() {
                        run_ws
                    } else {
                        self.whitespace_at(run_start + text.len()).0
                    };
                    self.pos += 1;
                    let (nodes, close_ws) = self.parse_scope(true);
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                    }
                    let (end_ws, after_ws) = self.whitespace_at(self.pos);
                    children.push(LexicalTree::new_children(
                        group_ws, nodes, true, close_ws, end_ws,
                    ));
                    // the group is pushed, start a new run after it
                    run_start = self.pos;
                    // check if the item continues after the `}`
                    if !self.continues_at(after_ws, &children, true) {
                        break;
                    }
                    self.pos = after_ws;
                    run_start = after_ws;
                    run_ws = end_ws;
                }
                b')' if depth == 1 => {
                    depth = 0;
                    self.pos += 1;
                    if self.is_control_head(run_start) {
                        match self.parse_braceless_body(&mut children, run_start, run_ws, closing) {
                            BracelessBody::None => {}
                            BracelessBody::End => {
                                run_start = self.pos;
                                break;
                            }
                            BracelessBody::Continue(ws) => {
                                run_start = self.pos;
                                run_ws = ws;
                            }
                        }
                    }
                }
                b'(' | b'[' => {
                    depth += 1;
                    self.pos += 1;
                }
                b'{' => {
                    // inside () or []
                    depth += 1;
                    self.pos += 1;
                }
                b')' | b']' | b'}' => {
                    depth = depth.saturating_sub(1);
                    self.pos += 1;
                }
                b'"' => self.skip_string(),
                b'\'' => self.skip_char(),
                b'/' if self.peek_at(self.pos + 1) == Some(b'/') => {
                    while let Some(c) = self.peek() {
                        if c == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                }
                b'/' if self.peek_at(self.pos + 1) == Some(b'*') => {
                    self.pos = match self.code[self.pos + 2..].find("*/") {
                        Some(i) => self.pos + 2 + i + 2,
                        None => self.code.len(),
                    };
                }
                b'#' if self.is_line_start(self.pos) => self.skip_directive(),
                c if depth == 0
                    && self.pos == run_start
                    && (c.is_ascii_alphabetic() || c == b'_') =>
                {
                    let word = self.word_at(self.pos);
                    self.pos += word.len();
                    if !matches!(word, "else" | "do") {
                        continue;
                    }
                    if word == "else" {
                        let (_, next) = self.whitespace_at(self.pos);
                        if self.word_at(next) == "if" {
                            // `else if (...)`, the body is after the `()`
                            continue;
                        }
                    }
                    match self.parse_braceless_body(&mut children, run_start, run_ws, closing) {
                        BracelessBody::None => {}
                        BracelessBody::End => {
                            run_start = self.pos;
                            break;
                        }
                        BracelessBody::Continue(ws) => {
                            run_start = self.pos;
                            run_ws = ws;
                        }
                    }
                }
                _ => self.pos += 1,
            }
        }
        self.finish_run(&mut children, run_start, run_ws, self.pos);

        let mut item = match children.len() {
            0 => return None,
            1 => children.pop()?,
            _ => {
                let end_ws = children.last().map(|x| x.end_ws).unwrap_or_default();
                LexicalTree::new_children(begin_ws, children, false, Whitespace::None, end_ws)
            }
        };
        if is_label {
            item.shift = Shift::Label;
        }
        Some(item)
    }

    /// Push the text run from `run_start` to `pos` (if not empty)
    fn finish_run(
        &self,
        children: &mut Vec<LexicalTree<'a>>,
        run_start: usize,
        run_ws: Whitespace,
        pos: usize,
    ) {
        let text = self.code[run_start..pos].trim_end();
        if !text.is_empty() {
            let (end_ws, _) = self.whitespace_at(run_start + text.len());
            let base_indent = self.line_indent(run_start);
            children.push(LexicalTree::new_text(run_ws, text, base_indent, end_ws));
        }
    }

    /// If the current run (from `run_start` to the current position, before the `:`)
    /// is a label: `public`, `private`, `protected`, `default` or `case ...`
    fn is_label_start(&self, run_start: usize) -> bool {
        matches!(
            self.code[run_start..self.pos].trim(),
            "public" | "private" | "protected" | "default"
        ) || self.word_at(run_start) == "case"
    }

    /// If the run starting at `run_start` is the head of a control statement
    /// with a condition `(...)`: `if`, `else if`, `for`, `while` or `switch`
    fn is_control_head(&self, run_start: usize) -> bool {
        match self.word_at(run_start) {
            "if" | "for" | "while" | "switch" => true,
            "else" => {
                let (_, next) = self.whitespace_at(run_start + 4);
                self.word_at(next) == "if"
            }
            _ => false,
        }
    }

    /// If the item continues at `pos` (after the whitespace following a `}`, if
    /// `after_brace`, or else following the body of a control statement without braces)
    fn continues_at(&self, pos: usize, children: &[LexicalTree<'a>], after_brace: bool) -> bool {
        match self.peek_at(pos) {
            Some(b';' | b',') => after_brace,
            Some(c) if c.is_ascii_alphabetic() => match self.word_at(pos) {
                "else" => true,
                "catch" => after_brace,
                // `do {} while (...);`
                "while" => matches!(
                    children.first(),
                    Some(LexicalTree {
                        node: Node::Text("do", _),
                        ..
                    })
                ),
                _ => false,
            },
            _ => false,
        }
    }

    /// Called right after the head of a control statement (the current run, from
    /// `run_start` to the current position). If the body is not in `{}`, push the head
    /// and the body (shifted by 1 level) to `children`.
    fn parse_braceless_body(
        &mut self,
        children: &mut Vec<LexicalTree<'a>>,
        run_start: usize,
        run_ws: Whitespace,
        closing: bool,
    ) -> BracelessBody {
        let (body_ws, body_start) = self.whitespace_at(self.pos);
        match self.peek_at(body_start) {
            None | Some(b'{' | b';' | b'}') => return BracelessBody::None,
            _ => {}
        }
        self.finish_run(children, run_start, run_ws, self.pos);
        self.pos = body_start;
        let Some(mut body) = self.parse_item(body_ws, closing) else {
            return BracelessBody::End;
        };
        body.shift = Shift::Body;
        let end_ws = body.end_ws;
        children.push(body);
        let (_, after_ws) = self.whitespace_at(self.pos);
        if !self.continues_at(after_ws, children, false) {
            return BracelessBody::End;
        }
        self.pos = after_ws;
        BracelessBody::Continue(end_ws)
    }

    /// Skip a preprocessor directive, including lines continued with `\`.
    /// The newline at the end is not consumed
    fn skip_directive(&mut self) {
        while let Some(c) = self.peek() {
            match c {
                b'\n' => {
                    let line = self.code[..self.pos].trim_end_matches(['\r', ' ', '\t']);
                    if !line.ends_with('\\') {
                        return;
                    }
                }
                b'/' if self.peek_at(self.pos + 1) == Some(b'*') => {
                    // block comment can span lines
                    self.pos = match self.code[self.pos + 2..].find("*/") {
                        Some(i) => self.pos + 2 + i + 2,
                        None => self.code.len(),
                    };
                    continue;
                }
                _ => {}
            }
            self.pos += 1;
        }
    }

    /// Skip a string literal starting at `"`, including raw string literals
    fn skip_string(&mut self) {
        let start = self.pos;
        self.pos += 1;
        if self.word_before(start).ends_with('R') {
            // raw string: R"delim(...)delim"
            let rest = &self.code[self.pos..];
            if let Some(open) = rest.find('(') {
                let terminator = format!("){}\"", &rest[..open]);
                self.pos = match rest[open..].find(&terminator) {
                    Some(i) => self.pos + open + i + terminator.len(),
                    None => self.code.len(),
                };
                return;
            }
        }
        self.skip_quoted(b'"');
    }

    /// Skip a char literal starting at `'`, or a digit separator (like `1'000`)
    fn skip_char(&mut self) {
        let is_digit_separator = self
            .word_before(self.pos)
            .bytes()
            .next()
            .is_some_and(|x| x.is_ascii_digit());
        self.pos += 1;
        if !is_digit_separator {
            self.skip_quoted(b'\'');
        }
    }

    /// Skip to after the closing quote (literals do not span lines)
    fn skip_quoted(&mut self, quote: u8) {
        while let Some(c) = self.peek() {
            if c == b'\n' {
                return;
            }
            self.pos += 1;
            if c == b'\\' {
                self.pos += 1;
            } else if c == quote {
                return;
            }
        }
        self.pos = self.pos.min(self.code.len());
    }
}

impl LexicalTree<'_> {
    /// Find a span of whole subtrees to try removing, given a window `(start, end)`.
    /// Start is inclusive and end is exclusive
    ///
    /// The returned span `(start', end')` is a run of sibling subtrees, where:
    /// - `end' <= end`: the span never goes past the input end, so spans found by
    ///   moving the window backwards (`end = start'`) never overlap
    /// - `start' < end'`, unless there is nothing before `end`, in which case
    ///   `start' >= end'` is returned
    ///
    /// Siblings are taken backwards from `end` as long as they fit in the window
    /// (but at least one is taken). If the only sibling taken is bigger than the
    /// window, its children are searched instead. If `end` is not on a boundary
    /// of the subtrees, it is moved backwards to the closest boundary.
    pub fn span(&self, start: usize, end: usize) -> (usize, usize) {
        let end = end.min(self.size);
        if start >= end {
            return (end, end);
        }
        let window = end - start;
        let found = match &self.node {
            Node::Text(..) => (end == self.size).then_some((0, self.size)),
            Node::Children(children) => children.span(0, end, window),
        };
        found.unwrap_or((end, end))
    }

    /// Get the full code
    pub fn code(&self, indent: usize) -> String {
        let mut code = String::with_capacity(self.len_upperbound(indent));
        self.fill_code_with_spans_removed(&mut code, &[], indent);
        code
    }

    /// Get the code with the given spans removed, appending to `code`.
    /// The spans can be in any order, and empty spans are ignored.
    ///
    /// Panics if any span does not fall in subtree boundaries
    pub fn fill_code_with_spans_removed(
        &self,
        code: &mut String,
        spans: &[(usize, usize)],
        indent: usize,
    ) {
        let mut writer = Writer {
            out: code,
            indent,
            pending: Whitespace::None,
            started: false,
        };
        self.write(&mut writer, 0, 0, spans);
        // keep the trailing newline (for example, after a preprocessor directive)
        if writer.started && writer.pending == Whitespace::Newline {
            writer.out.push('\n');
        }
    }

    fn write(&self, w: &mut Writer, base: usize, depth: usize, spans: &[(usize, usize)]) {
        let end = base + self.size;
        let mut recurse = false;
        for &(s, e) in spans {
            if s >= e || e <= base || s >= end {
                // empty or not intersecting
                continue;
            }
            if s <= base && end <= e {
                // fully removed
                return;
            }
            recurse = true;
        }
        if self.size == 0 {
            // nothing to write, and the whitespace should not apply
            return;
        }
        let depth = self.shift.apply(depth);
        w.add_ws(self.begin_ws);
        match &self.node {
            Node::Text(text, base_indent) => {
                assert!(
                    !recurse,
                    "span is not on a subtree boundary: it partially covers text {text:?}"
                );
                w.write(text, *base_indent, depth);
            }
            Node::Children(children) => {
                let mut offset = base;
                let mut inner_depth = depth;
                if children.braced {
                    if recurse {
                        for &(s, e) in spans {
                            let covers_open = s <= base && base < e;
                            let covers_close = s < end && end <= e;
                            assert!(
                                !covers_open && !covers_close,
                                "span is not on a subtree boundary: it partially covers a `{{}}`"
                            );
                        }
                    }
                    w.write_char('{', depth);
                    offset += 1;
                    inner_depth += 1;
                }
                for node in &children.nodes {
                    node.write(w, offset, inner_depth, spans);
                    offset += node.size;
                }
                if children.braced {
                    w.add_ws(children.close_ws);
                    w.write_char('}', depth);
                }
            }
        }
        w.add_ws(self.end_ws);
    }

    /// Remove a span of whole subtrees. The span must be a run of
    /// sibling subtrees (such as one returned by [`span`](Self::span)).
    /// Removing an empty span does nothing.
    ///
    /// Panics if the range does not fall in subtree boundaries
    pub fn remove(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        assert!(
            end <= self.size,
            "span ({start}, {end}) is out of bounds of size {}",
            self.size
        );
        match &mut self.node {
            Node::Text(text, _) => {
                assert!(
                    start == 0 && end == self.size,
                    "span ({start}, {end}) partially covers text {text:?}"
                );
                // removing the whole tree leaves an empty root
                self.node = Node::Children(Children {
                    nodes: Vec::new(),
                    braced: false,
                    close_ws: Whitespace::None,
                });
            }
            Node::Children(children) => {
                if children.braced && start == 0 && end == self.size {
                    // removing the whole root group
                    children.nodes.clear();
                    children.braced = false;
                    children.close_ws = Whitespace::None;
                } else {
                    children.remove(0, start, end);
                }
            }
        }
        self.size -= end - start;
    }
    /// Size of the tree in the coordinate space (see [`LexicalTree`])
    pub fn len(&self) -> usize {
        self.size
    }

    /// Upper bound of the length of the formatted code, i.e. [`code(indent)`](Self::code).
    ///
    /// This counts the whitespace requirements and the indentation that are added
    /// when formatting, which are not counted in [`len`](Self::len). It is an upper bound
    /// because:
    /// - When 2 nodes are joined, only the higher of the first node's `end_ws`
    ///   and the second node's `begin_ws` is emitted, but both are counted
    ///
    pub fn len_upperbound(&self, indent: usize) -> usize {
        self.len_upperbound_at_depth(indent, 0)
    }

    fn len_upperbound_at_depth(&self, indent: usize, depth: usize) -> usize {
        let depth = self.shift.apply(depth);
        let indent_bytes = indent * depth;
        let ws =
            self.begin_ws.len_upperbound(indent_bytes) + self.end_ws.len_upperbound(indent_bytes);
        match &self.node {
            // the following lines in the text are re-indented, the relative
            // indentation is not more than the indentation in the input
            Node::Text(text, _) => ws + text.len() + text.matches('\n').count() * indent_bytes,
            Node::Children(children) => {
                let inner_depth = if children.braced { depth + 1 } else { depth };
                let inner = children
                    .nodes
                    .iter()
                    .map(|x| x.len_upperbound_at_depth(indent, inner_depth))
                    .sum::<usize>();
                let braces = if children.braced {
                    // the close brace is at the same indentation as the open brace
                    2 + children.close_ws.len_upperbound(indent_bytes)
                } else {
                    0
                };
                ws + inner + braces
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Whitespace::{Newline as NL, None as NO, Space as SP};

    fn text(begin_ws: Whitespace, s: &'static str, end_ws: Whitespace) -> LexicalTree<'static> {
        LexicalTree {
            size: s.len(),
            begin_ws,
            end_ws,
            shift: Shift::None,
            node: Node::Text(s, 0),
        }
    }

    fn seq(
        begin_ws: Whitespace,
        nodes: Vec<LexicalTree<'static>>,
        end_ws: Whitespace,
    ) -> LexicalTree<'static> {
        LexicalTree {
            size: nodes.iter().map(|x| x.size).sum(),
            begin_ws,
            end_ws,
            shift: Shift::None,
            node: Node::Children(Children {
                nodes,
                braced: false,
                close_ws: NO,
            }),
        }
    }

    fn group(
        begin_ws: Whitespace,
        nodes: Vec<LexicalTree<'static>>,
        close_ws: Whitespace,
        end_ws: Whitespace,
    ) -> LexicalTree<'static> {
        LexicalTree {
            size: nodes.iter().map(|x| x.size).sum::<usize>() + 2,
            begin_ws,
            end_ws,
            shift: Shift::None,
            node: Node::Children(Children {
                nodes,
                braced: true,
                close_ws,
            }),
        }
    }

    /// ```c
    /// #define A 1
    /// int a;
    /// struct S {
    ///     int x;
    ///     void f(int y) { return; }
    /// };
    /// ```
    fn sample() -> LexicalTree<'static> {
        seq(
            NO,
            vec![
                // 0..11
                text(NO, "#define A 1", NL),
                // 11..17
                seq(NL, vec![text(NO, "int a;", NL)], NL),
                // 17..56
                seq(
                    NL,
                    vec![
                        // 17..25
                        text(NO, "struct S", SP),
                        // 25..55
                        group(
                            SP,
                            vec![
                                // 26..32
                                seq(NL, vec![text(NO, "int x;", NL)], NL),
                                // 32..54
                                seq(
                                    NL,
                                    vec![
                                        // 32..45
                                        text(NO, "void f(int y)", SP),
                                        // 45..54
                                        group(
                                            SP,
                                            vec![
                                                // 46..53
                                                seq(SP, vec![text(NO, "return;", SP)], SP),
                                            ],
                                            SP,
                                            NL,
                                        ),
                                    ],
                                    NL,
                                ),
                            ],
                            NL,
                            NO,
                        ),
                        // 55..56
                        text(NO, ";", NL),
                    ],
                    NL,
                ),
            ],
            NO,
        )
    }

    const SAMPLE: &str = "\
#define A 1
int a;
struct S {
    int x;
    void f(int y) { return; }
};
";

    #[test]
    fn test_code() {
        let tree = sample();
        assert_eq!(tree.len(), 56);
        assert_eq!(tree.code(4), SAMPLE);
        assert!(tree.len_upperbound(4) >= SAMPLE.len());
        assert_eq!(
            tree.code(0),
            "#define A 1\nint a;\nstruct S {\nint x;\nvoid f(int y) { return; }\n};\n"
        );
    }

    #[test]
    fn test_fill_code_with_spans_removed() {
        let tree = sample();
        let mut code = String::new();
        // remove `int a;` and `int x;`, in any order
        tree.fill_code_with_spans_removed(&mut code, &[(26, 32), (11, 17)], 4);
        assert_eq!(
            code,
            "#define A 1\nstruct S {\n    void f(int y) { return; }\n};\n"
        );

        let mut code = String::new();
        // remove inside the function body, empty span is ignored
        tree.fill_code_with_spans_removed(&mut code, &[(46, 53), (0, 0)], 4);
        assert_eq!(
            code,
            "#define A 1\nint a;\nstruct S {\n    int x;\n    void f(int y) { }\n};\n"
        );

        let mut code = String::new();
        // remove everything inside the struct
        tree.fill_code_with_spans_removed(&mut code, &[(26, 54)], 4);
        assert_eq!(code, "#define A 1\nint a;\nstruct S {\n};\n");
    }

    #[test]
    #[should_panic]
    fn test_fill_code_partial_text() {
        sample().fill_code_with_spans_removed(&mut String::new(), &[(12, 17)], 0);
    }

    #[test]
    #[should_panic]
    fn test_fill_code_partial_brace() {
        // covers the open brace but not the close brace
        sample().fill_code_with_spans_removed(&mut String::new(), &[(25, 32)], 0);
    }

    #[test]
    fn test_remove() {
        let mut tree = sample();
        tree.remove(46, 53);
        assert_eq!(tree.len(), 49);
        tree.remove(26, 32);
        assert_eq!(tree.len(), 43);
        // positions before removed spans are not affected
        tree.remove(11, 17);
        assert_eq!(tree.len(), 37);
        assert_eq!(
            tree.code(4),
            "#define A 1\nstruct S {\n    void f(int y) { }\n};\n"
        );
        tree.remove(0, 37);
        assert_eq!(tree.len(), 0);
        assert_eq!(tree.code(4), "");
    }

    #[test]
    #[should_panic]
    fn test_remove_partial_brace() {
        sample().remove(25, 54);
    }

    #[test]
    fn test_span() {
        let tree = sample();
        // whole struct fits
        assert_eq!(tree.span(0, 56), (0, 56));
        // the struct item is too big, search inside it: takes `;` but not the `{}`
        assert_eq!(tree.span(51, 56), (55, 56));
        // end is inside the struct item: takes the `{}` but not `struct S`
        assert_eq!(tree.span(20, 55), (25, 55));
        // `{}` is too big, search inside it, takes the function but not `int x;`
        assert_eq!(tree.span(30, 55), (32, 54));
        // takes `int x;`
        assert_eq!(tree.span(26, 32), (26, 32));
        // nothing in the `{}` before 26, move to before the `{}`
        assert_eq!(tree.span(20, 26), (17, 25));
        // end is not on a boundary (inside text): move back
        assert_eq!(tree.span(10, 14), (0, 11));
        // multiple siblings
        assert_eq!(tree.span(0, 17), (0, 17));
        // nothing before
        let (s, e) = tree.span(0, 0);
        assert!(s >= e);
    }

    #[test]
    fn test_span_reduction_walk() {
        // simulate the reducer moving the window backwards: spans never overlap
        // and always make progress
        let tree = sample();
        for window in [1, 3, 8, 20, 64] {
            let mut end = tree.len();
            let mut spans = Vec::new();
            loop {
                let (s, e) = tree.span(end.saturating_sub(window), end);
                if s >= e {
                    break;
                }
                assert!(
                    e <= end,
                    "window {window}: span ({s}, {e}) is past end {end}"
                );
                spans.push((s, e));
                end = s;
            }
            assert_eq!(end, 0, "window {window}: did not reach the start");
            // every span can be removed
            let mut code = String::new();
            tree.fill_code_with_spans_removed(&mut code, &spans, 0);
            let mut tree = sample();
            for (s, e) in spans {
                tree.remove(s, e);
            }
        }
    }

    /// Code of each child of the root, or of the `{}` at `path`
    /// (indices of children from the root)
    fn children_code(tree: &LexicalTree, path: &[usize]) -> Vec<String> {
        let mut node = tree;
        for i in path {
            let Node::Children(children) = &node.node else {
                panic!("not children")
            };
            node = &children.nodes[*i];
        }
        let Node::Children(children) = &node.node else {
            panic!("not children")
        };
        children.nodes.iter().map(|x| x.code(0)).collect()
    }

    fn check_sizes(tree: &LexicalTree) {
        match &tree.node {
            Node::Text(t, _) => {
                assert!(!t.is_empty());
                assert_eq!(tree.size, t.len());
                assert_eq!(
                    t.trim(),
                    *t,
                    "text should not have leading/trailing whitespace"
                );
            }
            Node::Children(c) => {
                let braces = if c.braced { 2 } else { 0 };
                assert_eq!(
                    tree.size,
                    c.nodes.iter().map(|x| x.size).sum::<usize>() + braces
                );
                c.nodes.iter().for_each(check_sizes);
            }
        }
    }

    #[test]
    fn test_parse_roundtrip() {
        let tree = LexicalTree::new(SAMPLE);
        check_sizes(&tree);
        assert_eq!(tree.code(4), SAMPLE);
        // re-indented
        let tree = LexicalTree::new("struct S {\n  int x;\n      int y;\n};\n");
        assert_eq!(tree.code(4), "struct S {\n    int x;\n    int y;\n};\n");
        assert_eq!(tree.code(0), "struct S {\nint x;\nint y;\n};\n");
        // empty
        let tree = LexicalTree::new("");
        assert_eq!(tree.len(), 0);
        assert_eq!(tree.code(4), "");
        let tree = LexicalTree::new(" \n\n");
        assert_eq!(tree.code(4), "");
    }

    #[test]
    fn test_parse_items() {
        let tree = LexicalTree::new(SAMPLE);
        assert_eq!(
            children_code(&tree, &[]),
            vec![
                "#define A 1\n",
                "int a;\n",
                "struct S {\nint x;\nvoid f(int y) { return; }\n};\n"
            ]
        );
        // inside the struct item: text, `{}`, `;`
        assert_eq!(
            children_code(&tree, &[2]),
            vec!["struct S", "{\nint x;\nvoid f(int y) { return; }\n}", ";\n"]
        );
        // inside the struct `{}`: members, the function is one item
        assert_eq!(
            children_code(&tree, &[2, 1]),
            vec!["int x;\n", "void f(int y) { return; }\n"]
        );
    }

    #[test]
    fn test_parse_item_continuation() {
        let code = "\
void f() {
    if (x) { a(); } else { b(); }
    do { c(); } while (x);
    try { d(); } catch (...) { }
    int arr[] = { 1, 2 }, b;
    while (x) { e(); }
    { f(); }
    g();
}
struct S {} s;
namespace n { int x; } void k() {}
";
        let tree = LexicalTree::new(code);
        check_sizes(&tree);
        assert_eq!(tree.code(4), code);
        assert_eq!(
            children_code(&tree, &[0, 1]),
            vec![
                "if (x) { a(); } else { b(); }\n",
                "do { c(); } while (x);\n",
                "try { d(); } catch (...) { }\n",
                "int arr[] = { 1, 2 }, b;\n",
                "while (x) { e(); }\n",
                "{ f(); }\n",
                "g();\n",
            ]
        );
        assert_eq!(
            children_code(&tree, &[]),
            vec![
                "void f() {\nif (x) { a(); } else { b(); }\ndo { c(); } while (x);\ntry { d(); } catch (...) { }\nint arr[] = { 1, 2 }, b;\nwhile (x) { e(); }\n{ f(); }\ng();\n}\n",
                // `}` followed by an identifier ends the item
                "struct S {}",
                "s;\n",
                "namespace n { int x; }",
                "void k() {}\n",
            ]
        );
    }

    #[test]
    fn test_parse_access_labels() {
        let tree = LexicalTree::new(
            "class C {\npublic:\n    int x;\nprivate :\n    int y;\n    A::B z;\n};\n",
        );
        check_sizes(&tree);
        assert_eq!(
            children_code(&tree, &[0, 1]),
            vec![
                "public:\n",
                "int x;\n",
                "private :\n",
                "int y;\n",
                "A::B z;\n"
            ]
        );
    }

    #[test]
    fn test_parse_ignored_braces() {
        let code = r#"#define X { \
    }
#define Y(a) a
const char* s = "{";
const char* r = R"x(})x";
char c = '{';
int n = 1'000;
int m = sizeof(struct { int x; });
auto l = [] { return 1; };
/* { */ int z; // }
"#;
        let tree = LexicalTree::new(code);
        check_sizes(&tree);
        assert_eq!(tree.code(0), code);
        assert_eq!(
            children_code(&tree, &[]),
            vec![
                "#define X { \\\n    }\n",
                "#define Y(a) a\n",
                "const char* s = \"{\";\n",
                "const char* r = R\"x(})x\";\n",
                "char c = '{';\n",
                "int n = 1'000;\n",
                "int m = sizeof(struct { int x; });\n",
                // `{}` not in `()` is a group
                "auto l = [] { return 1; };\n",
                "/* { */ int z;",
                "// }\n",
            ]
        );
    }

    #[test]
    fn test_parse_unbalanced() {
        // stray `}` is text
        let tree = LexicalTree::new("int a; }\nint b;\n");
        check_sizes(&tree);
        assert_eq!(tree.code(0), "int a; }\nint b;\n");
        // unterminated `{` is closed
        let tree = LexicalTree::new("void f() {\nint x;\n");
        check_sizes(&tree);
        assert_eq!(tree.code(0), "void f() {\nint x;\n}");
    }

    #[test]
    fn test_parse_reduction_walk() {
        // every span found in the parsed tree removes whole items or `{}` content,
        // so the braces are always balanced
        let code = "\
#include <foo.h>
namespace n {
struct S {
public:
    int x;
    void f(int y) { if (y) { return; } else { x = 1; } }
};
enum E { A, B };
}
int g(int a) { return a + 1; }
int h(int a) {
switch (a) {
case 1:
    if (a)
        return 1;
    else
        for (;;)
            a++;
default: { return 0; }
}
}
";
        let tree = LexicalTree::new(code);
        check_sizes(&tree);
        assert_eq!(
            tree.code(4),
            "\
#include <foo.h>
namespace n {
    struct S {
    public:
        int x;
        void f(int y) { if (y) { return; } else { x = 1; } }
    };
    enum E { A, B };
}
int g(int a) { return a + 1; }
int h(int a) {
    switch (a) {
    case 1:
        if (a)
            return 1;
        else
            for (;;)
                a++;
    default: { return 0; }
    }
}
"
        );
        assert!(tree.len_upperbound(4) >= tree.code(4).len());
        for window in [1, 2, 5, 10, 30, 100, 1000] {
            let mut end = tree.len();
            loop {
                let (s, e) = tree.span(end.saturating_sub(window), end);
                if s >= e {
                    break;
                }
                let mut out = String::new();
                tree.fill_code_with_spans_removed(&mut out, &[(s, e)], 0);
                assert_eq!(
                    out.matches('{').count(),
                    out.matches('}').count(),
                    "window {window}, span ({s}, {e}): unbalanced:\n{out}"
                );
                let mut removed = LexicalTree::new(code);
                removed.remove(s, e);
                assert_eq!(removed.code(0), out);
                check_sizes(&removed);
                end = s;
            }
            assert_eq!(end, 0);
        }
    }
    #[test]
    fn test_parse_case_labels() {
        let code = "\
void f(int x) {
  switch (x) {
      case 1:
  a();
          break;
  case A::B: b(); break;
  case ':':
  case 2: {
  c();
  }
  default:
  d();
  }
}
struct S { S() = default; };
";
        let tree = LexicalTree::new(code);
        check_sizes(&tree);
        assert_eq!(
            children_code(&tree, &[0, 1, 0, 1]),
            vec![
                "case 1:\n",
                "a();\n",
                "break;\n",
                "case A::B:",
                "b();",
                "break;\n",
                "case ':':\n",
                "case 2:",
                "{\nc();\n}\n",
                "default:\n",
                "d();\n",
            ]
        );
        let expected = "\
void f(int x) {
    switch (x) {
    case 1:
        a();
        break;
    case A::B: b(); break;
    case ':':
    case 2: {
        c();
    }
    default:
        d();
    }
}
struct S { S() = default; };
";
        assert_eq!(tree.code(4), expected);
        assert!(tree.len_upperbound(4) >= expected.len());
        // re-parsing the formatted code is stable
        assert_eq!(LexicalTree::new(expected).code(4), expected);
    }

    #[test]
    fn test_parse_braceless() {
        let code = "\
void f() {
if (a)
b();
else if (c)
  d();
     else
e();
for (int i = 0; i < 3; i++)
if (i)
while (x)
y();
do
z();
while (w);
while (x);
if (x) return;
if (a)
if (b)
c();
else
d();
if (x) { a(); } else
b();
}
";
        let tree = LexicalTree::new(code);
        check_sizes(&tree);
        let expected = "\
void f() {
    if (a)
        b();
    else if (c)
        d();
    else
        e();
    for (int i = 0; i < 3; i++)
        if (i)
            while (x)
                y();
    do
        z();
    while (w);
    while (x);
    if (x) return;
    if (a)
        if (b)
            c();
        else
            d();
    if (x) { a(); } else
        b();
}
";
        assert_eq!(tree.code(4), expected);
        assert!(tree.len_upperbound(4) >= expected.len());
        let unindented = expected
            .lines()
            .map(|x| format!("{}\n", x.trim_start()))
            .collect::<String>();
        assert_eq!(tree.code(0), unindented);
        assert_eq!(
            children_code(&tree, &[0, 1]),
            vec![
                "if (a)\nb();\nelse if (c)\nd();\nelse\ne();\n",
                "for (int i = 0; i < 3; i++)\nif (i)\nwhile (x)\ny();\n",
                "do\nz();\nwhile (w);\n",
                "while (x);\n",
                "if (x) return;\n",
                "if (a)\nif (b)\nc();\nelse\nd();\n",
                "if (x) { a(); } else\nb();\n",
            ]
        );
        // re-parsing the formatted code is stable
        assert_eq!(LexicalTree::new(expected).code(4), expected);
    }
    #[test]
    fn test_parse_multiline_text() {
        let code = "\
namespace n {
template <typename T>
class C {
public:
    int x = foo(1,
                2);
    /* a
     * b
     */
};
  template <typename T>

  struct D {};
}
";
        let tree = LexicalTree::new(code);
        check_sizes(&tree);
        let expected = "\
namespace n {
    template <typename T>
    class C {
    public:
        int x = foo(1,
                    2);
        /* a
         * b
         */
    };
    template <typename T>

    struct D {};
}
";
        assert_eq!(tree.code(4), expected);
        assert!(tree.len_upperbound(4) >= expected.len());
        assert_eq!(LexicalTree::new(expected).code(4), expected);
        // raw string is not changed
        let code = "namespace n {\nconst char* s = R\"(a\n  b)\";\n}\n";
        assert_eq!(
            LexicalTree::new(code).code(4),
            "namespace n {\n    const char* s = R\"(a\n  b)\";\n}\n"
        );
    }
}
