//! Inline free-text and `@tag` / `@tag:value` / `@not:` query tokenizer, parser, and matcher.

use super::model::{FilterTagDef, ListRow, TagKind};

#[derive(Clone, Debug)]
pub(super) enum FilterTerm {
    Text(String),
    BoolTag { name: String, negated: bool },
    FieldTag { name: String, needle: String, negated: bool },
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
        }
    }
}

pub(super) struct ParsedFilter {
    pub(super) terms: Vec<FilterTerm>,
    pub(super) errors: Vec<String>,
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

pub(super) fn parse_filter(input: &str, tags: &[FilterTagDef], is_typing: bool) -> ParsedFilter {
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

fn parse_tag_expr(
    expr: &str,
    negated: bool,
    is_last_unfinished: bool,
    tags: &[FilterTagDef],
    terms: &mut Vec<FilterTerm>,
    errors: &mut Vec<String>,
) {
    let prefix = if negated { "@not:" } else { "@" };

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
                TagKind::Valued { .. } => {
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
