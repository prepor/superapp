//! Zero-dependency, streaming-safe Markdown (CommonMark + GFM) to [`RichDoc`] parser.
//!
//! Converts agent responses (both finalized turns and live streaming deltas, including
//! unclosed fenced code blocks) into Superapp's universal [`RichDoc`] brick tree so macOS
//! GPUI (`render_rich_doc`) and Android Compose (`RichDocumentBrick`) render identical,
//! selectable, clickable-link Markdown with zero WebView overhead.

use crate::ui::{Align, DocBlock, DocMode, InlineSpan, RichDoc};

/// Parses Markdown text into a [`RichDoc`] (`DocMode::Reader`).
/// Safe for partial/streaming input (e.g. unclosed fenced code blocks or trailing syntax).
pub fn parse_markdown_to_rich_doc(input: &str) -> RichDoc {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let mut quote_seq = 0usize;
    let blocks = parse_blocks(&lines, 0, &mut quote_seq);
    RichDoc {
        mode: DocMode::Reader,
        fallback_note: None,
        blocks,
    }
}

fn parse_blocks(lines: &[&str], depth: usize, quote_seq: &mut usize) -> Vec<DocBlock> {
    if depth > 8 {
        let joined = lines.join("\n").trim().to_string();
        if joined.is_empty() {
            return Vec::new();
        }
        return vec![DocBlock::Paragraph {
            align: Align::Left,
            truncate: false,
            spans: parse_inline_markdown(&joined),
        }];
    }

    let mut blocks = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // 1. Fenced code block (``` or ~~~, 3+ chars; tolerates unclosed fence during streaming)
        if let Some((fence_char, fence_len)) = parse_fence_open(trimmed) {
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                if is_fence_close(lines[i].trim(), fence_char, fence_len) {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            let code = code_lines.join("\n");
            if !code.is_empty() {
                blocks.push(DocBlock::CodeBlock { text: code });
            }
            continue;
        }

        // 2. ATX Heading (# .. ######)
        if let Some((level, heading_text)) = parse_atx_heading(trimmed) {
            blocks.push(DocBlock::Heading {
                level: level.clamp(1, 4),
                align: Align::Left,
                spans: parse_inline_markdown(heading_text),
            });
            i += 1;
            continue;
        }

        // 3. Horizontal rule (---, ***, ___)
        if is_thematic_break(trimmed) {
            blocks.push(DocBlock::Rule);
            i += 1;
            continue;
        }

        // 4. GFM Pipe Table (header row + separator row `| --- | --- |`)
        if i + 1 < lines.len()
            && looks_like_table_row(trimmed)
            && is_table_separator(lines[i + 1].trim())
        {
            let header_cells = split_table_cells(trimmed);
            let headers: Vec<Vec<InlineSpan>> = header_cells
                .into_iter()
                .map(|c| parse_inline_markdown(c.trim()))
                .collect();
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_trimmed = lines[i].trim();
                if row_trimmed.is_empty() || !looks_like_table_row(row_trimmed) {
                    break;
                }
                let mut cells = split_table_cells(row_trimmed);
                if cells.len() < headers.len() {
                    cells.resize(headers.len(), String::new());
                } else if cells.len() > headers.len() && !headers.is_empty() {
                    cells.truncate(headers.len());
                }
                rows.push(
                    cells
                        .into_iter()
                        .map(|c| parse_inline_markdown(c.trim()))
                        .collect(),
                );
                i += 1;
            }
            blocks.push(DocBlock::Table {
                headers,
                rows,
                col_aligns: Vec::new(),
            });
            continue;
        }

        // 5. Blockquote (`> ...`)
        if trimmed.starts_with('>') {
            let mut quoted_lines = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim_start();
                if let Some(rest) = t.strip_prefix('>') {
                    let content = rest.strip_prefix(' ').unwrap_or(rest);
                    quoted_lines.push(content);
                    i += 1;
                } else {
                    break;
                }
            }
            let inner = parse_blocks(&quoted_lines, depth + 1, quote_seq);
            if !inner.is_empty() {
                *quote_seq += 1;
                blocks.push(DocBlock::Quote {
                    toggle_id: format!("md-q-{}", *quote_seq),
                    collapsed_label: None,
                    expanded: true,
                    blocks: inner,
                });
            }
            continue;
        }

        // 6. Unordered or Ordered List
        if let Some((ordered, base_indent, _)) = parse_list_marker(line) {
            let mut items: Vec<Vec<DocBlock>> = Vec::new();
            while i < lines.len() {
                let cur = lines[i];
                if cur.trim().is_empty() {
                    // Blank line stays in list only if next non-blank line continues same list level.
                    let mut look = i + 1;
                    while look < lines.len() && lines[look].trim().is_empty() {
                        look += 1;
                    }
                    if look < lines.len()
                        && let Some((next_ord, next_indent, _)) = parse_list_marker(lines[look])
                        && next_ord == ordered
                        && next_indent <= base_indent + 1
                    {
                        i = look;
                        continue;
                    }
                    break;
                }
                let Some((cur_ord, cur_indent, first_rest)) = parse_list_marker(cur) else {
                    break;
                };
                if cur_ord != ordered || cur_indent > base_indent + 1 {
                    break;
                }
                i += 1;

                // Normalize GFM task list checkboxes (`[ ] ` / `[x] `).
                let first_line = normalize_task_prefix(first_rest);
                let mut item_lines: Vec<String> = vec![first_line];
                let min_sub_indent = cur_indent + 2;

                while i < lines.len() {
                    let next = lines[i];
                    if next.trim().is_empty() {
                        // Look ahead for indented continuation belonging to this item.
                        let mut look = i + 1;
                        while look < lines.len() && lines[look].trim().is_empty() {
                            look += 1;
                        }
                        if look < lines.len() && leading_spaces(lines[look]) >= min_sub_indent {
                            item_lines.push(String::new());
                            i += 1;
                            continue;
                        }
                        break;
                    }
                    let ind = leading_spaces(next);
                    if ind >= min_sub_indent {
                        item_lines.push(strip_leading_spaces(next, min_sub_indent).to_string());
                        i += 1;
                    } else if parse_list_marker(next).is_some()
                        || parse_fence_open(next.trim()).is_some()
                        || parse_atx_heading(next.trim()).is_some()
                        || is_thematic_break(next.trim())
                        || next.trim().starts_with('>')
                    {
                        break;
                    } else {
                        // Lazy paragraph continuation line inside list item.
                        item_lines.push(next.trim().to_string());
                        i += 1;
                    }
                }

                let refs: Vec<&str> = item_lines.iter().map(String::as_str).collect();
                let parsed_item = parse_blocks(&refs, depth + 1, quote_seq);
                if !parsed_item.is_empty() {
                    items.push(parsed_item);
                }
            }
            if !items.is_empty() {
                blocks.push(DocBlock::List { ordered, items });
            }
            continue;
        }

        // 7. Paragraph: collect until blank line or block-level starter
        let mut para_lines = vec![line];
        i += 1;
        while i < lines.len() {
            let next = lines[i];
            let nt = next.trim();
            if nt.is_empty()
                || parse_fence_open(nt).is_some()
                || parse_atx_heading(nt).is_some()
                || is_thematic_break(nt)
                || nt.starts_with('>')
                || parse_list_marker(next).is_some()
                || (i + 1 < lines.len()
                    && looks_like_table_row(nt)
                    && is_table_separator(lines[i + 1].trim()))
            {
                break;
            }
            para_lines.push(next);
            i += 1;
        }

        let mut spans = Vec::new();
        for (li, pl) in para_lines.iter().enumerate() {
            if li > 0 {
                spans.push(InlineSpan::LineBreak);
            }
            let cleaned = pl.strip_suffix('\\').unwrap_or(pl).trim_end();
            spans.extend(parse_inline_markdown(cleaned));
        }
        if !spans.is_empty() {
            blocks.push(DocBlock::Paragraph {
                align: Align::Left,
                truncate: false,
                spans,
            });
        }
    }

    blocks
}

fn leading_spaces(s: &str) -> usize {
    let mut n = 0usize;
    for ch in s.chars() {
        match ch {
            ' ' => n += 1,
            '\t' => n += 4,
            _ => break,
        }
    }
    n
}

fn strip_leading_spaces(s: &str, max_cols: usize) -> &str {
    let mut cols = 0usize;
    let mut byte_idx = 0usize;
    for (idx, ch) in s.char_indices() {
        if cols >= max_cols {
            break;
        }
        match ch {
            ' ' => {
                cols += 1;
                byte_idx = idx + 1;
            }
            '\t' => {
                cols += 4;
                byte_idx = idx + 1;
            }
            _ => break,
        }
    }
    &s[byte_idx..]
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let info = &trimmed[count..];
    // Backtick fence info string cannot contain backticks (otherwise it's an inline code span).
    if first == '`' && info.contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_fence_close(trimmed: &str, fence_char: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn parse_atx_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let text = rest.trim();
    // Strip optional closing `###` sequence preceded by whitespace.
    let stripped = text
        .trim_end_matches('#')
        .strip_suffix(' ')
        .map(str::trim_end)
        .unwrap_or(text);
    if stripped.is_empty() {
        return None;
    }
    Some((hashes as u8, stripped))
}

fn is_thematic_break(trimmed: &str) -> bool {
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if !matches!(ch, '-' | '*' | '_') {
            return false;
        }
        match marker {
            None => {
                marker = Some(ch);
                count = 1;
            }
            Some(m) if m == ch => count += 1,
            Some(_) => return false,
        }
    }
    count >= 3
}

fn looks_like_table_row(trimmed: &str) -> bool {
    trimmed.contains('|') && trimmed.len() >= 3
}

fn is_table_separator(trimmed: &str) -> bool {
    if !trimmed.contains('|') || !trimmed.contains('-') {
        return false;
    }
    let cells = split_table_cells(trimmed);
    if cells.is_empty() {
        return false;
    }
    cells.iter().all(|cell| {
        let c = cell.trim();
        if c.is_empty() {
            return false;
        }
        let body = c
            .strip_prefix(':')
            .unwrap_or(c)
            .strip_suffix(':')
            .unwrap_or(c.strip_prefix(':').unwrap_or(c));
        !body.is_empty() && body.bytes().all(|b| b == b'-')
    })
}

fn split_table_cells(trimmed: &str) -> Vec<String> {
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
            && next == '|'
        {
            cur.push('|');
            chars.next();
            continue;
        }
        if ch == '|' {
            cells.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    cells.push(cur);
    cells
}

fn parse_list_marker(line: &str) -> Option<(bool, usize, &str)> {
    let indent = leading_spaces(line);
    let trimmed = line.trim_start_matches([' ', '\t']);
    // Unordered list: `- `, `* `, `+ `
    for prefix in ["- ", "* ", "+ ", "-\t", "*\t", "+\t"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return Some((false, indent, rest));
        }
    }
    // Ordered list: `1. ` or `1) `
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if (1..=9).contains(&digits) {
        let after_digits = &trimmed[digits..];
        if let Some(rest) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
            .or_else(|| after_digits.strip_prefix(".\t"))
            .or_else(|| after_digits.strip_prefix(")\t"))
        {
            return Some((true, indent, rest));
        }
    }
    None
}

fn normalize_task_prefix(rest: &str) -> String {
    if let Some(tail) = rest.strip_prefix("[ ] ") {
        format!("☐ {tail}")
    } else if let Some(tail) = rest
        .strip_prefix("[x] ")
        .or_else(|| rest.strip_prefix("[X] "))
    {
        format!("☑ {tail}")
    } else {
        rest.to_string()
    }
}

// =============================================================================
// Inline Markdown Parser (`**bold**`, `*italic*`, `` `code` ``, `~~strike~~`, `[links](url)`)
// =============================================================================

#[derive(Clone, Copy, Default)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    underline: bool,
}

pub fn parse_inline_markdown(input: &str) -> Vec<InlineSpan> {
    let mut out = Vec::new();
    parse_inline_into(input, InlineStyle::default(), None, 0, &mut out);
    merge_adjacent_text_spans(out)
}

fn push_text(out: &mut Vec<InlineSpan>, text: &str, style: InlineStyle, code: bool, link: Option<&str>) {
    if text.is_empty() {
        return;
    }
    out.push(InlineSpan::Text {
        text: text.to_string(),
        bold: style.bold,
        italic: style.italic,
        underline: style.underline || link.is_some(),
        strike: style.strike,
        code,
        color: None,
        link: link.map(str::to_string),
    });
}

fn parse_inline_into(
    s: &str,
    style: InlineStyle,
    link: Option<&str>,
    depth: usize,
    out: &mut Vec<InlineSpan>,
) {
    if depth > 6 {
        push_text(out, s, style, false, link);
        return;
    }

    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut plain_start = 0usize;

    let flush_plain = |out: &mut Vec<InlineSpan>, start: usize, end: usize| {
        if end > start {
            push_text(out, &s[start..end], style, false, link);
        }
    };

    while i < bytes.len() {
        let b = bytes[i];

        // 1. Backslash escape for ASCII punctuation
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            flush_plain(out, plain_start, i);
            push_text(out, &s[i + 1..i + 2], style, false, link);
            i += 2;
            plain_start = i;
            continue;
        }

        // 2. Inline code span (`...` or ``...``)
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            let content_start = i + ticks;
            if let Some(close_rel) = find_closing_backticks(&s[content_start..], ticks) {
                flush_plain(out, plain_start, i);
                let mut code_slice = &s[content_start..content_start + close_rel];
                if code_slice.len() >= 2
                    && code_slice.starts_with(' ')
                    && code_slice.ends_with(' ')
                    && !code_slice.trim().is_empty()
                {
                    code_slice = &code_slice[1..code_slice.len() - 1];
                }
                push_text(out, code_slice, style, true, link);
                i = content_start + close_rel + ticks;
                plain_start = i;
                continue;
            }
        }

        // 3. Markdown link `[label](url)` (avoid nested links if already inside a link)
        if b == b'['
            && link.is_none()
            && let Some((label, url, next_i)) = parse_markdown_link(s, i)
        {
            flush_plain(out, plain_start, i);
            let mut link_style = style;
            link_style.underline = true;
            parse_inline_into(label, link_style, Some(url), depth + 1, out);
            i = next_i;
            plain_start = i;
            continue;
        }

        // 4. Bare autolink `https://...`, `http://...`, `superapp://panel/...`, or `panel://...`
        let b_low = b.to_ascii_lowercase();
        if matches!(b_low, b'h' | b's' | b'p')
            && link.is_none()
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && !bytes[..i].ends_with(b"://")
        {
            let rest = &s[i..];
            let starts_ci = |prefix: &str| {
                rest.get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            };
            let is_http = starts_ci("https://") || starts_ci("http://");
            let is_panel = !is_http
                && (i == 0 || bytes[i - 1] != b'/')
                && (starts_ci("superapp://panel/") || starts_ci("panel://"));
            if is_http || is_panel {
                let mut end = i;
                while end < bytes.len()
                    && !bytes[end].is_ascii_whitespace()
                    && !matches!(bytes[end], b'<' | b'>' | b'"' | b'\'' | b'`')
                {
                    end += 1;
                }
                let url = trim_trailing_url_punct(&s[i..end]);
                let valid = if is_http {
                    url.len() > 10
                } else {
                    crate::panel::parse_superapp_panel_link(url).is_some()
                };
                if valid {
                    flush_plain(out, plain_start, i);
                    let mut link_style = style;
                    link_style.underline = true;
                    push_text(out, url, link_style, false, Some(url));
                    i += url.len();
                    plain_start = i;
                    continue;
                }
            }
        }

        // 5. Strikethrough `~~text~~`
        if b == b'~'
            && s[i..].starts_with("~~")
            && let Some(end_rel) = find_delimited(&s[i + 2..], "~~")
        {
            let inner = &s[i + 2..i + 2 + end_rel];
            if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                flush_plain(out, plain_start, i);
                let mut st = style;
                st.strike = true;
                parse_inline_into(inner, st, link, depth + 1, out);
                i = i + 2 + end_rel + 2;
                plain_start = i;
                continue;
            }
        }

        // 6. Bold+Italic `***...***`, Bold `**...**` / `__...__`, Italic `*...*` / `_..._`
        if b == b'*' || b == b'_' {
            let marker_byte = b;
            let is_underscore = marker_byte == b'_';
            // Prevent snake_case identifiers (`agent_turn_contexts`) from triggering underscore emphasis!
            let prev_alnum = i > 0 && bytes[i - 1].is_ascii_alphanumeric();
            if !(is_underscore && prev_alnum) {
                let run_len = bytes[i..].iter().take_while(|&&c| c == marker_byte).count();
                let try_lengths: &[usize] = match run_len {
                    3.. => &[3, 2, 1],
                    2 => &[2, 1],
                    _ => &[1],
                };
                let mut matched = false;
                for &dlen in try_lengths {
                    let delim = &s[i..i + dlen];
                    let after_open = i + dlen;
                    if after_open >= bytes.len() || bytes[after_open].is_ascii_whitespace() {
                        continue;
                    }
                    if let Some(end_rel) =
                        find_emphasis_close(&s[after_open..], delim, is_underscore)
                    {
                        let inner = &s[after_open..after_open + end_rel];
                        if !inner.is_empty() && !inner.ends_with(char::is_whitespace) {
                            flush_plain(out, plain_start, i);
                            let mut st = style;
                            match dlen {
                                3 => {
                                    st.bold = true;
                                    st.italic = true;
                                }
                                2 => st.bold = true,
                                _ => st.italic = true,
                            }
                            parse_inline_into(inner, st, link, depth + 1, out);
                            i = after_open + end_rel + dlen;
                            plain_start = i;
                            matched = true;
                            break;
                        }
                    }
                }
                if matched {
                    continue;
                }
            }
        }

        // Advance cleanly by one UTF-8 character.
        let ch_len = s[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    flush_plain(out, plain_start, bytes.len());
}

fn find_closing_backticks(s: &str, ticks: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if run == ticks {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn parse_markdown_link(s: &str, start: usize) -> Option<(&str, &str, usize)> {
    let bytes = s.as_bytes();
    let mut i = start + 1;
    let mut bracket_depth = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    break;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    if bracket_depth != 0 || i + 1 >= bytes.len() || bytes[i + 1] != b'(' {
        return None;
    }
    let label = &s[start + 1..i];
    let url_start = i + 2;
    let mut j = url_start;
    let mut paren_depth = 1usize;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' if j + 1 < bytes.len() => j += 2,
            b'(' => {
                paren_depth += 1;
                j += 1;
            }
            b')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    break;
                }
                j += 1;
            }
            b'\n' => return None,
            _ => j += 1,
        }
    }
    if paren_depth != 0 {
        return None;
    }
    let raw_url = s[url_start..j].trim();
    // Strip optional link title `https://example.com "Title"`.
    let url = raw_url.split_whitespace().next().unwrap_or("");
    let url = url
        .strip_prefix('<')
        .and_then(|u| u.strip_suffix('>'))
        .unwrap_or(url);
    if url.is_empty()
        || !(url
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            || url
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
            || url
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("mailto:"))
            || crate::panel::parse_superapp_panel_link(url).is_some())
    {
        return None;
    }
    Some((label, url, j + 1))
}

fn trim_trailing_url_punct(mut url: &str) -> &str {
    loop {
        if let Some(stripped) = url.strip_suffix(['.', ',', ';', ':', '!', '?']) {
            url = stripped;
            continue;
        }
        if url.ends_with(')') && url.matches('(').count() < url.matches(')').count() {
            url = &url[..url.len() - 1];
            continue;
        }
        break;
    }
    url
}

fn find_delimited(s: &str, delim: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let dbytes = delim.as_bytes();
    let mut i = 0usize;
    while i + dbytes.len() <= bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if &bytes[i..i + dbytes.len()] == dbytes {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_emphasis_close(s: &str, delim: &str, is_underscore: bool) -> Option<usize> {
    let bytes = s.as_bytes();
    let dbytes = delim.as_bytes();
    let mut i = 0usize;
    while i + dbytes.len() <= bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        // Skip inline code spans so `*` inside `` `a * b` `` never prematurely closes emphasis.
        if bytes[i] == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if let Some(close_rel) = find_closing_backticks(&s[i + ticks..], ticks) {
                i += ticks + close_rel + ticks;
                continue;
            }
        }
        if &bytes[i..i + dbytes.len()] == dbytes {
            let after = i + dbytes.len();
            let next_alnum = after < bytes.len() && bytes[after].is_ascii_alphanumeric();
            // For underscores, closing `_` must not be immediately followed by an alphanumeric char.
            // Also ensure exact delimiter length match (don't match `*` inside `**` unless intended).
            let prev_same = i > 0 && bytes[i - 1] == dbytes[0];
            let next_same = after < bytes.len() && bytes[after] == dbytes[0];
            if !(is_underscore && next_alnum) && !prev_same && !next_same {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn merge_adjacent_text_spans(spans: Vec<InlineSpan>) -> Vec<InlineSpan> {
    let mut merged: Vec<InlineSpan> = Vec::with_capacity(spans.len());
    for span in spans {
        if let (
            Some(InlineSpan::Text {
                text: prev_text,
                bold: pb,
                italic: pi,
                underline: pu,
                strike: ps,
                code: pc,
                color: pcol,
                link: pl,
            }),
            InlineSpan::Text {
                text,
                bold,
                italic,
                underline,
                strike,
                code,
                color,
                link,
            },
        ) = (merged.last_mut(), &span)
            && *pb == *bold
            && *pi == *italic
            && *pu == *underline
            && *ps == *strike
            && *pc == *code
            && *pcol == *color
            && *pl == *link
        {
            prev_text.push_str(text);
            continue;
        }
        merged.push(span);
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headings_lists_code_quotes_tables_rules_and_inline_styles() {
        let md = "\
# Weekly Summary

Here is **bold**, *italic*, ***both***, `agent_turn_contexts`, ~~old~~, and [Anthropic](https://anthropic.com).
Snake case `my_var_name` and plain my_var_name stay unitalicized.

## Action Items

- First item with **emphasis**
  - Nested bullet
- [x] Done task
- [ ] Open task

1. Step one
2. Step two

> Quoted context line
> with **bold** inside

| Table | Rows |
| --- | ---: |
| `threads` | 2392 |
| `agent_chats` | 1 |

---

```sql
SELECT id, subject FROM threads LIMIT 5;
```
";

        let doc = parse_markdown_to_rich_doc(md);
        assert!(matches!(doc.blocks[0], DocBlock::Heading { level: 1, .. }));
        assert!(matches!(doc.blocks[1], DocBlock::Paragraph { .. }));
        assert!(matches!(doc.blocks[2], DocBlock::Heading { level: 2, .. }));
        assert!(matches!(doc.blocks[3], DocBlock::List { ordered: false, .. }));
        assert!(matches!(doc.blocks[4], DocBlock::List { ordered: true, .. }));
        assert!(matches!(
            doc.blocks[5],
            DocBlock::Quote {
                collapsed_label: None,
                expanded: true,
                ..
            }
        ));
        assert!(matches!(doc.blocks[6], DocBlock::Table { .. }));
        assert!(matches!(doc.blocks[7], DocBlock::Rule));
        assert!(matches!(doc.blocks[8], DocBlock::CodeBlock { ref text } if text.contains("SELECT id, subject")));

        // Verify inline formatting + snake_case non-italicization inside paragraph #1
        if let DocBlock::Paragraph { spans, .. } = &doc.blocks[1] {
            assert!(spans.iter().any(|s| matches!(s, InlineSpan::Text { text, bold: true, italic: false, .. } if text == "bold")));
            assert!(spans.iter().any(|s| matches!(s, InlineSpan::Text { text, italic: true, bold: false, .. } if text == "italic")));
            assert!(spans.iter().any(|s| matches!(s, InlineSpan::Text { text, bold: true, italic: true, .. } if text == "both")));
            assert!(spans.iter().any(|s| matches!(s, InlineSpan::Text { text, code: true, .. } if text == "agent_turn_contexts")));
            assert!(spans.iter().any(|s| matches!(s, InlineSpan::Text { text, strike: true, .. } if text == "old")));
            assert!(spans.iter().any(|s| matches!(s, InlineSpan::Text { text, link: Some(url), .. } if text == "Anthropic" && url == "https://anthropic.com")));
            assert!(spans.iter().any(|s| matches!(s, InlineSpan::Text { text, italic: false, .. } if text.contains("plain my_var_name stay unitalicized"))));
        } else {
            panic!("expected paragraph");
        }
    }

    #[test]
    fn handles_unclosed_code_fence_during_live_streaming() {
        let partial = "Running query:\n\n```sql\nSELECT COUNT(*) FROM threads";
        let doc = parse_markdown_to_rich_doc(partial);
        assert_eq!(doc.blocks.len(), 2);
        assert!(matches!(doc.blocks[0], DocBlock::Paragraph { .. }));
        assert!(matches!(doc.blocks[1], DocBlock::CodeBlock { ref text } if text == "SELECT COUNT(*) FROM threads"));
    }

    #[test]
    fn parses_superapp_panel_links_and_rejects_unsafe_schemes() {
        let md = "Open [Inbox Dashboard](superapp://panel/custom.inbox-dashboard), \
                  [Billing Thread](superapp://panel/mail.thread/thr-101), \
                  [Spend Chart](panel://custom.transient.spend-1), \
                  [Upper Web](HTTPS://example.com/upper), and ignore [XSS](javascript:alert(1)).";
        let doc = parse_markdown_to_rich_doc(md);
        let DocBlock::Paragraph { spans, .. } = &doc.blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(spans.iter().any(|s| matches!(
            s,
            InlineSpan::Text { text, link: Some(u), .. }
            if text == "Inbox Dashboard" && u == "superapp://panel/custom.inbox-dashboard"
        )));
        assert!(spans.iter().any(|s| matches!(
            s,
            InlineSpan::Text { text, link: Some(u), .. }
            if text == "Billing Thread" && u == "superapp://panel/mail.thread/thr-101"
        )));
        assert!(spans.iter().any(|s| matches!(
            s,
            InlineSpan::Text { text, link: Some(u), .. }
            if text == "Spend Chart" && u == "panel://custom.transient.spend-1"
        )));
        assert!(spans.iter().any(|s| matches!(
            s,
            InlineSpan::Text { text, link: Some(u), .. }
            if text == "Upper Web" && u == "HTTPS://example.com/upper"
        )));
        assert!(!spans.iter().any(|s| matches!(
            s,
            InlineSpan::Text { link: Some(u), .. } if u.contains("javascript:")
        )));
    }

    #[test]
    fn parses_bare_superapp_panel_autolinks_while_leaving_code_and_invalid_plain() {
        let md = "See superapp://panel/mail.inbox, panel://sql.query/threads, \
                  Docs:https://example.com/docs, Link:superapp://panel/mail.accounts, \
                  Open:panel://custom.panels, Superapp://panel/agent.sessions, PANEL://mail.draft/new. \
                  Keep `superapp://panel/custom.panels` as code and ignore \
                  superapp://panel/unknown.kind, foo/panel://mail.inbox, and superapp://panel://mail.inbox.";
        let doc = parse_markdown_to_rich_doc(md);
        let DocBlock::Paragraph { spans, .. } = &doc.blocks[0] else {
            panic!("expected paragraph");
        };
        for expected in [
            "superapp://panel/mail.inbox",
            "panel://sql.query/threads",
            "https://example.com/docs",
            "superapp://panel/mail.accounts",
            "panel://custom.panels",
            "Superapp://panel/agent.sessions",
            "PANEL://mail.draft/new",
        ] {
            assert!(
                spans.iter().any(|s| matches!(
                    s,
                    InlineSpan::Text { text, link: Some(u), code: false, .. }
                    if text == expected && u == expected
                )),
                "expected bare autolink {expected} in spans={spans:?}"
            );
        }
        assert!(spans.iter().any(|s| matches!(
            s,
            InlineSpan::Text { text, link: None, code: true, .. }
            if text == "superapp://panel/custom.panels"
        )));
        assert!(!spans.iter().any(|s| matches!(
            s,
            InlineSpan::Text { link: Some(u), .. } if u.contains("unknown.kind")
        )));
        assert!(!spans.iter().any(|s| matches!(
            s,
            InlineSpan::Text { link: Some(u), .. } if u == "panel://mail.inbox"
        )));
    }
}
