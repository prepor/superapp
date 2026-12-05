//! Bounded pure-Rust HTML tokenizer and tree builder modeled on Omamail.
//!
//! Enforces strict size, node-count, attribute, and depth caps so hostile or
//! pathological newsletters can never exhaust memory or stack space.

pub const MAX_INPUT: usize = 16 * 1024 * 1024;
pub const MAX_NODES: usize = 100_000;
pub const MAX_DEPTH: usize = 128;
pub const MAX_ATTRS: usize = 1024;
pub const MAX_OUTPUT: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attr {
    pub name: String,
    pub value: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Root,
    Element,
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub kind: NodeKind,
    pub name: String,
    pub attrs: Vec<Attr>,
    pub children: Vec<Node>,
    pub text: String,
    pub self_closing: bool,
    /// Raw text inside `<script>`, `<style>`, `<textarea>`, `<title>` — never treated as prose.
    pub raw: bool,
}

impl Node {
    pub fn root() -> Self {
        Self {
            kind: NodeKind::Root,
            name: String::new(),
            attrs: Vec::new(),
            children: Vec::new(),
            text: String::new(),
            self_closing: false,
            raw: false,
        }
    }

    pub fn element(name: impl Into<String>) -> Self {
        Self {
            kind: NodeKind::Element,
            name: name.into(),
            attrs: Vec::new(),
            children: Vec::new(),
            text: String::new(),
            self_closing: false,
            raw: false,
        }
    }

    pub fn text(text: impl Into<String>) -> Self {
        Self {
            kind: NodeKind::Text,
            name: String::new(),
            attrs: Vec::new(),
            children: Vec::new(),
            text: text.into(),
            self_closing: false,
            raw: false,
        }
    }

    pub fn is_text(&self) -> bool {
        self.kind == NodeKind::Text
    }

    pub fn is_element(&self) -> bool {
        self.kind == NodeKind::Element
    }

    pub fn attr(&self, name: &str) -> &str {
        self.attrs
            .iter()
            .find(|a| a.name == name)
            .and_then(|a| a.value.as_deref())
            .unwrap_or("")
    }

    pub fn has(&self, name: &str) -> bool {
        self.attrs.iter().any(|a| a.name == name)
    }

    pub fn remove(&mut self, name: &str) {
        self.attrs.retain(|a| a.name != name);
    }

    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        let val = value.into();
        if let Some(a) = self.attrs.iter_mut().find(|a| a.name == name) {
            a.value = Some(val);
        } else {
            self.attrs.push(Attr {
                name: name.into(),
                value: Some(val),
            });
        }
    }

    pub fn plain_text_concat(&self) -> String {
        let mut out = String::new();
        self.collect_text(&mut out, 0);
        out
    }

    fn collect_text(&self, out: &mut String, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        if self.is_text() {
            if !self.raw {
                out.push_str(&self.text);
            }
            return;
        }
        for c in &self.children {
            c.collect_text(out, depth + 1);
        }
    }
}

pub fn is_void(name: &str) -> bool {
    matches!(
        name,
        "img"
            | "br"
            | "hr"
            | "input"
            | "meta"
            | "link"
            | "area"
            | "base"
            | "col"
            | "embed"
            | "source"
            | "track"
            | "wbr"
            | "param"
            | "keygen"
    )
}

fn is_ascii_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0c)
}

fn is_tag_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.')
}

fn parse_tag(s: &str, start: usize) -> Option<(Node, bool, usize, bool)> {
    let b = s.as_bytes();
    let mut i = start + 1;
    let closing = b.get(i) == Some(&b'/');
    if closing {
        i += 1;
    }
    if !b.get(i).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let begin = i;
    while i < b.len() && is_tag_name_byte(b[i]) {
        i += 1;
    }
    let mut node = Node::element(s[begin..i].to_ascii_lowercase());
    while i < b.len() {
        while i < b.len() && is_ascii_space(b[i]) {
            i += 1;
        }
        if i == b.len() {
            break;
        }
        if b[i] == b'>' {
            return Some((node, closing, i + 1, true));
        }
        if b[i] == b'/' {
            node.self_closing = b.get(i + 1) == Some(&b'>');
            i += 1;
            continue;
        }
        let attr_begin = i;
        while i < b.len() && !is_ascii_space(b[i]) && !matches!(b[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        if i == attr_begin {
            i += 1;
            continue;
        }
        let key = s[attr_begin..i].to_ascii_lowercase();
        while i < b.len() && is_ascii_space(b[i]) {
            i += 1;
        }
        let mut value = None;
        if b.get(i) == Some(&b'=') {
            i += 1;
            while i < b.len() && is_ascii_space(b[i]) {
                i += 1;
            }
            if b.get(i).is_some_and(|c| matches!(c, b'\'' | b'"')) {
                let quote = b[i];
                i += 1;
                let val_begin = i;
                while i < b.len() && b[i] != quote {
                    i += 1;
                }
                value = Some(super::policy::decode_entities(&s[val_begin..i]));
                if i < b.len() {
                    i += 1;
                }
            } else {
                let val_begin = i;
                while i < b.len() && !is_ascii_space(b[i]) && b[i] != b'>' {
                    i += 1;
                }
                value = Some(super::policy::decode_entities(&s[val_begin..i]));
            }
        }
        node.attrs.push(Attr { name: key, value });
        if node.attrs.len() > MAX_ATTRS {
            return Some((node, closing, b.len(), false));
        }
    }
    Some((node, closing, b.len(), false))
}

fn implied_close(new_tag: &str, open_tag: &str) -> bool {
    match new_tag {
        "li" => open_tag == "li",
        "p" => open_tag == "p",
        "dt" | "dd" => matches!(open_tag, "dt" | "dd"),
        "tr" => matches!(open_tag, "tr" | "td" | "th"),
        "td" | "th" => matches!(open_tag, "td" | "th"),
        "thead" | "tbody" | "tfoot" => matches!(open_tag, "thead" | "tbody" | "tfoot"),
        "option" => open_tag == "option",
        _ => false,
    }
}

fn table_scoped(name: &str) -> bool {
    matches!(
        name,
        "tr" | "td" | "th" | "thead" | "tbody" | "tfoot" | "caption"
    )
}

fn open_cell_index(stack: &[Node]) -> Option<usize> {
    for (i, v) in stack.iter().enumerate().skip(1).rev() {
        if matches!(v.name.as_str(), "td" | "th") {
            return Some(i);
        }
        if v.name == "table" {
            return None;
        }
    }
    None
}

fn pop_to_parent(stack: &mut Vec<Node>) {
    if let Some(n) = stack.pop()
        && let Some(parent) = stack.last_mut()
    {
        parent.children.push(n);
    }
}

fn bump_nodes(count: &mut usize, add: usize) -> Result<(), &'static str> {
    *count = count.checked_add(add).ok_or("html_too_complex")?;
    if *count > MAX_NODES {
        return Err("html_too_complex");
    }
    Ok(())
}

/// Parses untrusted HTML into a bounded DOM tree.
pub fn parse(input: &str) -> Result<Node, &'static str> {
    if input.len() > MAX_INPUT {
        return Err("html_too_large");
    }
    let mut stack = vec![Node::root()];
    let mut at = 0usize;
    let mut count = 1usize;
    let mut ignored_depth = 0usize;

    while at < input.len() {
        let Some(offset) = input[at..].find('<') else {
            bump_nodes(&mut count, 1)?;
            if let Some(top) = stack.last_mut() {
                top.children
                    .push(Node::text(super::policy::decode_entities(&input[at..])));
            }
            break;
        };
        let open = at + offset;
        if open > at {
            bump_nodes(&mut count, 1)?;
            if let Some(top) = stack.last_mut() {
                top.children
                    .push(Node::text(super::policy::decode_entities(&input[at..open])));
            }
        }
        if input[open..].starts_with("<!--") {
            at = input[open + 4..]
                .find("-->")
                .map_or(input.len(), |v| open + 4 + v + 3);
            continue;
        }
        if input[open..].starts_with("<!") || input[open..].starts_with("<?") {
            at = input[open..]
                .find('>')
                .map_or(input.len(), |v| open + v + 1);
            continue;
        }
        let Some((mut node, closing, end, terminated)) = parse_tag(input, open) else {
            bump_nodes(&mut count, 1)?;
            if let Some(top) = stack.last_mut() {
                top.children.push(Node::text("<"));
            }
            at = open + 1;
            continue;
        };
        at = end;
        if node.attrs.len() > MAX_ATTRS {
            return Err("html_too_complex");
        }
        if !terminated {
            break;
        }
        if closing {
            if ignored_depth > 0 {
                ignored_depth -= 1;
                continue;
            }
            let scoped = table_scoped(&node.name);
            if let Some(i) = stack
                .iter()
                .rposition(|v| v.name == node.name || (scoped && v.name == "table"))
                .filter(|&i| stack[i].name == node.name)
            {
                while stack.len() > i && stack.len() > 1 {
                    pop_to_parent(&mut stack);
                }
            }
            continue;
        }
        if matches!(node.name.as_str(), "tr" | "td" | "th")
            && ignored_depth == 0
            && let Some(cell) = open_cell_index(&stack)
        {
            while stack.len() > cell + 1 {
                pop_to_parent(&mut stack);
            }
        }
        while ignored_depth == 0
            && stack.len() > 1
            && stack
                .last()
                .is_some_and(|top| implied_close(&node.name, &top.name))
        {
            pop_to_parent(&mut stack);
        }

        // Raw-text elements (<script>, <style>, <textarea>, <title>, <xmp>, <noframes>, <noembed>)
        // swallow content verbatim so mXSS breakouts cannot smuggle markup inside them.
        if matches!(
            node.name.as_str(),
            "script" | "style" | "textarea" | "title" | "xmp" | "noframes" | "noembed"
        ) && !node.self_closing
        {
            let needle = format!("</{}", node.name);
            let mut search = at;
            let mut found = None;
            while let Some(off) = input[search..].find('<') {
                let pos = search + off;
                let end_needle = pos + needle.len();
                if input
                    .as_bytes()
                    .get(pos..end_needle)
                    .is_some_and(|slice| slice.eq_ignore_ascii_case(needle.as_bytes()))
                {
                    let next_byte = input.as_bytes().get(end_needle).copied();
                    if next_byte.is_none_or(|c| c == b'>' || is_ascii_space(c) || c == b'/')
                        && let Some(gt) = input[end_needle..].find('>')
                    {
                        found = Some((pos, end_needle + gt + 1));
                        break;
                    }
                }
                search = pos + 1;
            }
            let (raw_end, next_at) = found.unwrap_or((input.len(), input.len()));
            if raw_end > at {
                bump_nodes(&mut count, 1)?;
                let mut raw_text = Node::text(&input[at..raw_end]);
                raw_text.raw = true;
                node.children.push(raw_text);
            }
            bump_nodes(&mut count, 1)?;
            if let Some(top) = stack.last_mut() {
                top.children.push(node);
            }
            at = next_at;
            continue;
        }

        bump_nodes(&mut count, 1)?;
        if is_void(&node.name) || node.self_closing {
            if let Some(top) = stack.last_mut() {
                top.children.push(node);
            }
        } else if stack.len() >= MAX_DEPTH {
            // Unwrap past depth cap: ignore deeper open tag while tracking depth so its
            // matching close tag does not pop a live ancestor.
            ignored_depth += 1;
            continue;
        } else {
            stack.push(node);
        }
    }

    while stack.len() > 1 {
        pop_to_parent(&mut stack);
    }
    Ok(stack.pop().unwrap_or_else(Node::root))
}

pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// Serializes a sanitized DOM back into bounded HTML markup.
pub fn serialize(node: &Node) -> Result<String, &'static str> {
    let mut out = String::new();
    write_node(node, &mut out, 0)?;
    Ok(out)
}

fn write_node(node: &Node, out: &mut String, depth: usize) -> Result<(), &'static str> {
    if depth > MAX_DEPTH + 4 || out.len() > MAX_OUTPUT {
        return Err("html_too_complex");
    }
    match node.kind {
        NodeKind::Root => {
            for c in &node.children {
                write_node(c, out, depth + 1)?;
            }
        }
        NodeKind::Text => {
            if node.raw {
                out.push_str(&node.text);
            } else {
                out.push_str(&escape_text(&node.text));
            }
        }
        NodeKind::Element => {
            out.push('<');
            out.push_str(&node.name);
            for a in &node.attrs {
                out.push(' ');
                out.push_str(&a.name);
                if let Some(v) = &a.value {
                    out.push_str("=\"");
                    out.push_str(&escape_attr(v));
                    out.push('"');
                }
            }
            out.push('>');
            if !is_void(&node.name) {
                for c in &node.children {
                    write_node(c, out, depth + 1)?;
                }
                out.push_str("</");
                out.push_str(&node.name);
                out.push('>');
            }
        }
    }
    if out.len() > MAX_OUTPUT {
        return Err("html_too_complex");
    }
    Ok(())
}
