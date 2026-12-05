//! Inline free-text and `@tag` / `@tag:value` / `@not:` query tokenizer, parser, and matcher.

use super::model::{FilterTagDef, ListRow, TagKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DateCompareOp {
    Eq,
    Gt,
    Ge,
    Lt,
    Le,
}

#[derive(Clone, Debug)]
pub(crate) enum FilterTerm {
    Text(String),
    BoolTag { name: String, negated: bool },
    FieldTag { name: String, needle: String, negated: bool },
    DateTag {
        name: String,
        op: DateCompareOp,
        literal: String,
        negated: bool,
    },
}

fn date_literal_bounds(lit: &str) -> Option<(String, String)> {
    let lower = lit.trim().to_ascii_lowercase();
    if lower.len() == 4 && lower.bytes().all(|b| b.is_ascii_digit()) {
        return Some((format!("{lower}-01-01"), format!("{lower}-12-31")));
    }
    if lower.len() == 7
        && lower.as_bytes()[4] == b'-'
        && lower[..4].bytes().all(|b| b.is_ascii_digit())
        && lower[5..].bytes().all(|b| b.is_ascii_digit())
    {
        return Some((format!("{lower}-01"), format!("{lower}-31")));
    }
    if lower.len() == 10
        && lower.as_bytes()[4] == b'-'
        && lower.as_bytes()[7] == b'-'
        && lower[..4].bytes().all(|b| b.is_ascii_digit())
        && lower[5..7].bytes().all(|b| b.is_ascii_digit())
        && lower[8..10].bytes().all(|b| b.is_ascii_digit())
    {
        return Some((lower.clone(), lower));
    }
    None
}

fn match_date_value(row_iso_day: &str, op: DateCompareOp, literal: &str) -> bool {
    let Some((lo, hi)) = date_literal_bounds(literal) else {
        // Relative literals (`today`, `yesterday`) are evaluated authoritatively by SQLite in
        // live mode (`server_matched = true`); match verbatim if a row directly carries it.
        return row_iso_day.eq_ignore_ascii_case(literal);
    };
    let day = row_iso_day.trim();
    if day.len() < 10 {
        return false;
    }
    let day10 = &day[..10];
    match op {
        DateCompareOp::Eq => day10 >= lo.as_str() && day10 <= hi.as_str(),
        DateCompareOp::Gt => day10 > hi.as_str(),
        DateCompareOp::Ge => day10 >= lo.as_str(),
        DateCompareOp::Lt => day10 < lo.as_str(),
        DateCompareOp::Le => day10 <= hi.as_str(),
    }
}

impl FilterTerm {
    pub(super) fn matches(&self, row: &ListRow) -> bool {
        match self {
            FilterTerm::Text(q) => {
                row.title.to_lowercase().contains(q)
                    || row.subtitle.to_lowercase().contains(q)
                    || row.meta.to_lowercase().contains(q)
                    || row.search_blob.to_lowercase().contains(q)
                    || row.cells.iter().any(|c| c.to_lowercase().contains(q))
            }
            FilterTerm::BoolTag { name, negated } => {
                let present = row.bool_tags.iter().any(|t| t == name);
                if *negated { !present } else { present }
            }
            FilterTerm::FieldTag {
                name,
                needle,
                negated,
            } => {
                let matched = row
                    .field_tags
                    .get(name)
                    .map(|vals| vals.iter().any(|v| v.to_lowercase().contains(needle)))
                    .unwrap_or(false);
                if *negated { !matched } else { matched }
            }
            FilterTerm::DateTag {
                name,
                op,
                literal,
                negated,
            } => {
                let matched = row
                    .field_tags
                    .get(name)
                    .map(|vals| vals.iter().any(|v| match_date_value(v, *op, literal)))
                    .unwrap_or(false);
                if *negated { !matched } else { matched }
            }
        }
    }
}

pub(crate) struct ParsedFilter {
    pub(crate) terms: Vec<FilterTerm>,
    pub(crate) errors: Vec<String>,
}

/// Case-insensitive ASCII prefix strip (used for `@not:` / `@NOT:`).
pub(super) fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

pub(super) fn find_tag_def<'a>(name: &str, tags: &'a [FilterTagDef]) -> Option<&'a FilterTagDef> {
    tags.iter().find(|t| t.name.eq_ignore_ascii_case(name))
}

pub(crate) fn parse_filter(input: &str, tags: &[FilterTagDef], is_typing: bool) -> ParsedFilter {
    let (tokens, unclosed_quote) = tokenize_filter(input);
    let mut terms = Vec::new();
    let mut errors = Vec::new();
    let token_count = tokens.len();

    if unclosed_quote && !is_typing {
        errors.push("Unclosed quote in filter".into());
    }

    for (idx, raw) in tokens.into_iter().enumerate() {
        let is_last_unfinished =
            is_typing && idx + 1 == token_count && !input.ends_with(char::is_whitespace);

        if let Some(rest) = raw.strip_prefix('@') {
            if rest.is_empty() {
                if !is_last_unfinished {
                    errors.push("Incomplete `@` tag".into());
                }
                continue;
            }
            if let Some(neg_rest) = strip_prefix_ascii_ci(rest, "not:") {
                if neg_rest.is_empty() {
                    if !is_last_unfinished {
                        errors.push("Expected tag after `@not:`".into());
                    }
                    continue;
                }
                parse_tag_expr(neg_rest, true, is_last_unfinished, tags, &mut terms, &mut errors);
                continue;
            }
            parse_tag_expr(rest, false, is_last_unfinished, tags, &mut terms, &mut errors);
        } else {
            let clean = raw.trim_matches('"').to_lowercase();
            if !clean.is_empty() {
                terms.push(FilterTerm::Text(clean));
            }
        }
    }

    ParsedFilter { terms, errors }
}

/// Returns `true` if `needle` occurs in `haystack_lc` at the start or immediately after any
/// non-alphanumeric delimiter (space, `_`, `-`, `.`, `/`, `:`, etc.). Both arguments must already
/// be lowercased.
fn contains_at_boundary(haystack_lc: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut search_start = 0;
    while let Some(rel) = haystack_lc[search_start..].find(needle) {
        let idx = search_start + rel;
        if idx == 0 {
            return true;
        }
        if let Some(prev) = haystack_lc[..idx].chars().next_back()
            && !prev.is_alphanumeric()
        {
            return true;
        }
        let step = haystack_lc[idx..]
            .chars()
            .next()
            .map_or(1, char::len_utf8);
        search_start = idx + step;
    }
    false
}

/// Relevance tier (lower = better match) for client-side plain-text filtering across ALL
/// `ListView` panels. Used with a stable sort so rows within the same relevance tier preserve
/// their natural panel ordering (chronological, alphabetical, size-sorted, etc.).
///
/// Tiers:
/// - `0`: Exact `title` match
/// - `1`: `title` prefix match
/// - `2`: All plain terms match at word/segment boundaries in `title`
/// - `3`: All plain terms appear anywhere in `title`
/// - `4`: Exact match on `subtitle`, a visible `cells` entry, or a structured `field_tags` value
/// - `5`: All plain terms match at word/segment boundaries across visible/structured fields
/// - `6`: All plain terms appear anywhere across visible/structured fields (`title`, `subtitle`,
///   `meta`, `cells`, `field_tags`)
/// - `7`: Match relies on `search_blob` (incidental body / DDL / description mentions)
pub(super) fn plain_text_relevance(row: &ListRow, terms: &[&str]) -> u8 {
    if terms.is_empty() {
        return 0;
    }

    let title_lc = row.title.to_lowercase();
    let joined_owned;
    let joined: &str = if terms.len() == 1 {
        terms[0]
    } else {
        joined_owned = terms.join(" ");
        &joined_owned
    };

    if title_lc == joined {
        return 0;
    }
    if title_lc.starts_with(joined) {
        return 1;
    }
    if terms.iter().all(|q| contains_at_boundary(&title_lc, q)) {
        return 2;
    }
    if terms.iter().all(|q| title_lc.contains(q)) {
        return 3;
    }

    let subtitle_lc = row.subtitle.to_lowercase();
    let cells_lc: Vec<String> = row.cells.iter().map(|c| c.to_lowercase()).collect();
    let field_vals_lc: Vec<String> = row
        .field_tags
        .values()
        .flat_map(|vs| vs.iter())
        .map(|v| v.to_lowercase())
        .collect();

    if subtitle_lc == joined
        || cells_lc.iter().any(|c| c == joined)
        || field_vals_lc.iter().any(|v| v == joined)
    {
        return 4;
    }

    if terms.iter().all(|q| {
        contains_at_boundary(&title_lc, q)
            || contains_at_boundary(&subtitle_lc, q)
            || cells_lc.iter().any(|c| contains_at_boundary(c, q))
            || field_vals_lc.iter().any(|v| contains_at_boundary(v, q))
    }) {
        return 5;
    }

    let meta_lc = row.meta.to_lowercase();
    if terms.iter().all(|q| {
        title_lc.contains(q)
            || subtitle_lc.contains(q)
            || meta_lc.contains(q)
            || cells_lc.iter().any(|c| c.contains(q))
            || field_vals_lc.iter().any(|v| v.contains(q))
    }) {
        return 6;
    }

    7
}

fn is_valid_date_literal(v: &str) -> bool {
    if v.eq_ignore_ascii_case("today") || v.eq_ignore_ascii_case("yesterday") {
        return true;
    }
    let b = v.as_bytes();
    if b.len() == 4 && b.iter().all(u8::is_ascii_digit) {
        return true;
    }
    if b.len() == 7
        && b[4] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && let Ok(m) = v[5..7].parse::<u8>()
    {
        return (1..=12).contains(&m);
    }
    if b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
        && let (Ok(m), Ok(d)) = (v[5..7].parse::<u8>(), v[8..10].parse::<u8>())
    {
        return (1..=12).contains(&m) && (1..=31).contains(&d);
    }
    false
}

fn split_date_operator(expr: &str) -> Option<(&str, &str, &str)> {
    for op in [">=", "<=", ">", "<", "=", ":"] {
        if let Some((name, val)) = expr.split_once(op) {
            return Some((name, op, val));
        }
    }
    None
}

fn parse_tag_expr(
    expr: &str,
    negated: bool,
    is_last_unfinished: bool,
    tags: &[FilterTagDef],
    terms: &mut Vec<FilterTerm>,
    errors: &mut Vec<String>,
) {
    let prefix = if negated { "@not:" } else { "@" };

    if let Some((tag_name, op, val)) = split_date_operator(expr)
        && let Some(def) = find_tag_def(&tag_name.to_lowercase(), tags)
        && matches!(def.kind, TagKind::Date)
    {
        let needle = val.trim_matches('"').trim();
        if needle.is_empty() {
            if !is_last_unfinished {
                errors.push(format!("Expected date after `{}{}{}`", prefix, tag_name, op));
            }
        } else if !is_valid_date_literal(needle) {
            if !is_last_unfinished {
                errors.push(format!(
                    "Invalid date `{}` (use YYYY-MM-DD, YYYY-MM, YYYY, today, or yesterday)",
                    needle
                ));
            }
        } else {
            let cmp_op = match op {
                ">" => DateCompareOp::Gt,
                ">=" => DateCompareOp::Ge,
                "<" => DateCompareOp::Lt,
                "<=" => DateCompareOp::Le,
                _ => DateCompareOp::Eq,
            };
            terms.push(FilterTerm::DateTag {
                name: def.name.to_lowercase(),
                op: cmp_op,
                literal: needle.to_lowercase(),
                negated,
            });
        }
        return;
    }

    if let Some((tag_name, val)) = expr.split_once(':') {
        let name = tag_name.to_lowercase();
        let needle = val.trim_matches('"').to_lowercase();
        match find_tag_def(&name, tags) {
            Some(def) => match def.kind {
                TagKind::Bool => {
                    if !is_last_unfinished {
                        errors.push(format!("`@{}` does not take a value", def.name));
                    }
                }
                TagKind::Valued { .. } => {
                    if needle.is_empty() {
                        if !is_last_unfinished {
                            errors.push(format!("Expected value after `{}{}:`", prefix, tag_name));
                        }
                    } else {
                        terms.push(FilterTerm::FieldTag {
                            name,
                            needle,
                            negated,
                        });
                    }
                }
                TagKind::Date => {
                    if needle.is_empty() {
                        if !is_last_unfinished {
                            errors.push(format!("Expected date after `{}{}:`", prefix, tag_name));
                        }
                    } else if !is_valid_date_literal(&needle) {
                        if !is_last_unfinished {
                            errors.push(format!(
                                "Invalid date `{}` (use YYYY-MM-DD, YYYY-MM, YYYY, today, or yesterday)",
                                needle
                            ));
                        }
                    } else {
                        terms.push(FilterTerm::DateTag {
                            name,
                            op: DateCompareOp::Eq,
                            literal: needle,
                            negated,
                        });
                    }
                }
            },
            None => {
                if !is_last_unfinished {
                    errors.push(format!("Unknown tag `@{}`", tag_name));
                }
            }
        }
    } else {
        let name = expr.to_lowercase();
        match find_tag_def(&name, tags) {
            Some(def) => match def.kind {
                TagKind::Bool => terms.push(FilterTerm::BoolTag { name, negated }),
                TagKind::Valued { .. } | TagKind::Date => {
                    if !is_last_unfinished {
                        errors.push(format!("`{}{}` requires a value", prefix, def.name));
                    }
                }
            },
            None => {
                if !is_last_unfinished {
                    errors.push(format!("Unknown tag `@{}`", expr));
                }
            }
        }
    }
}

fn tokenize_filter(input: &str) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    (out, in_quotes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags() -> Vec<FilterTagDef> {
        vec![
            FilterTagDef::boolean("unread", "Unread"),
            FilterTagDef::valued("from", "Sender", vec!["Elena Rostova".into()]),
        ]
    }

    #[test]
    fn validates_negated_and_positive_tag_kinds_and_quotes() {
        let t = tags();

        // @not:from: with empty value must NOT push a hiding term
        let empty_neg = parse_filter("@not:from:", &t, false);
        assert!(empty_neg.terms.is_empty());
        assert_eq!(empty_neg.errors.len(), 1);

        // @not:from (valued tag without value) reports error instead of matching everything
        let missing_val = parse_filter("@not:from", &t, false);
        assert!(missing_val.terms.is_empty());
        assert_eq!(missing_val.errors.len(), 1);

        // @unread:foo and @not:unread:foo reject values on bool tags
        let bool_with_val = parse_filter("@unread:foo @not:unread:bar", &t, false);
        assert!(bool_with_val.terms.is_empty());
        assert_eq!(bool_with_val.errors.len(), 2);

        // Case-insensitive @NOT:unread parses cleanly
        let ci_neg = parse_filter("@NOT:unread", &t, false);
        assert!(ci_neg.errors.is_empty());
        assert_eq!(ci_neg.terms.len(), 1);

        // Unclosed quote errors when not typing, silent while typing
        let unclosed_blur = parse_filter("@from:\"Elena", &t, false);
        assert!(unclosed_blur.errors.iter().any(|e| e.contains("Unclosed quote")));
        let unclosed_typing = parse_filter("@from:\"Elena", &t, true);
        assert!(unclosed_typing.errors.is_empty());
    }
}
