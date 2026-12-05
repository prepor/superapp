//! Live `@tag` and value autocomplete generation and quote-aware prefix extraction.

use super::model::{AutocompleteItem, FilterTagDef, TagKind};
use super::query::{find_tag_def, strip_prefix_ascii_ci};

/// Extracts the trailing filter token for `@` autocomplete while respecting
/// double-quoted values containing spaces (e.g. `@from:"Elena R`).
pub(super) fn trailing_token(input: &str) -> &str {
    let mut in_quotes = false;
    let mut token_start: Option<usize> = None;

    for (idx, ch) in input.char_indices() {
        if ch == '"' {
            in_quotes = !in_quotes;
            if token_start.is_none() {
                token_start = Some(idx);
            }
        } else if ch.is_whitespace() && !in_quotes {
            token_start = None;
        } else if token_start.is_none() {
            token_start = Some(idx);
        }
    }

    match token_start {
        Some(start) => &input[start..],
        None => "",
    }
}

pub(super) fn compute_autocomplete_items(
    filter_text: &str,
    filter_focused: bool,
    tags: &[FilterTagDef],
) -> Vec<AutocompleteItem> {
    if !filter_focused {
        return Vec::new();
    }
    let token = trailing_token(filter_text);
    let Some(body) = token.strip_prefix('@') else {
        return Vec::new();
    };
    let mut out = Vec::new();

    if let Some(neg_prefix) = strip_prefix_ascii_ci(body, "not:") {
        if let Some((tag_name, val_part)) = neg_prefix.split_once(':') {
            push_value_suggestions(tag_name, val_part, "@not:", token, tags, &mut out);
            return out.into_iter().take(8).collect();
        }
        let needle = neg_prefix.to_lowercase();
        for def in tags {
            if def.name.to_lowercase().starts_with(&needle) {
                let (display, insert_text) = match &def.kind {
                    TagKind::Bool | TagKind::Switch => {
                        (format!("@not:{}", def.name), format!("@not:{} ", def.name))
                    }
                    TagKind::Valued { .. } | TagKind::Date => {
                        (format!("@not:{}:", def.name), format!("@not:{}:", def.name))
                    }
                    TagKind::Numeric => {
                        (format!("@not:{}>", def.name), format!("@not:{}>", def.name))
                    }
                };
                out.push(AutocompleteItem {
                    display,
                    detail: format!("Exclude {}", def.description.to_lowercase()),
                    replacement_prefix: token.to_string(),
                    insert_text,
                });
            }
        }
        return out.into_iter().take(8).collect();
    }

    if let Some((tag_name, val_part)) = body.split_once(':') {
        push_value_suggestions(tag_name, val_part, "@", token, tags, &mut out);
        return out.into_iter().take(8).collect();
    }

    let needle = body.to_lowercase();
    for def in tags {
        if needle.is_empty() || def.name.to_lowercase().starts_with(&needle) {
            let (display, insert) = match &def.kind {
                TagKind::Bool | TagKind::Switch => {
                    (format!("@{}", def.name), format!("@{} ", def.name))
                }
                TagKind::Valued { .. } | TagKind::Date => {
                    (format!("@{}:", def.name), format!("@{}:", def.name))
                }
                TagKind::Numeric => (format!("@{}>", def.name), format!("@{}>", def.name)),
            };
            out.push(AutocompleteItem {
                display,
                detail: def.description.clone(),
                replacement_prefix: token.to_string(),
                insert_text: insert,
            });
        }
    }
    if needle.is_empty() || "not".starts_with(&needle) {
        out.push(AutocompleteItem {
            display: "@not:".into(),
            detail: "Negate a tag".into(),
            replacement_prefix: token.to_string(),
            insert_text: "@not:".into(),
        });
    }
    out.into_iter().take(8).collect()
}

fn push_value_suggestions(
    tag_name: &str,
    val_part: &str,
    prefix: &str,
    token: &str,
    tags: &[FilterTagDef],
    out: &mut Vec<AutocompleteItem>,
) {
    let val_lower = val_part.trim_matches('"').to_lowercase();
    if let Some(def) = find_tag_def(tag_name, tags)
        && let TagKind::Valued { suggestions } = &def.kind
    {
        for s in suggestions {
            if val_lower.is_empty() || s.to_lowercase().contains(&val_lower) {
                let formatted = if s.contains(' ') {
                    format!("{}{}:\"{}\" ", prefix, def.name, s)
                } else {
                    format!("{}{}:{} ", prefix, def.name, s)
                };
                out.push(AutocompleteItem {
                    display: format!("{}{}:{}", prefix, def.name, s),
                    detail: def.description.clone(),
                    replacement_prefix: token.to_string(),
                    insert_text: formatted,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags() -> Vec<FilterTagDef> {
        vec![
            FilterTagDef::boolean("unread", "Unread"),
            FilterTagDef::valued("from", "Sender", vec!["Elena Rostova".into(), "Marcus".into()]),
        ]
    }

    #[test]
    fn trailing_token_preserves_quoted_spaces() {
        assert_eq!(trailing_token("hello @from:\"Elena R"), "@from:\"Elena R");
        assert_eq!(trailing_token("@from:\"Elena Rostova\" "), "");
        assert_eq!(trailing_token("café @from:el"), "@from:el");
    }

    #[test]
    fn negated_valued_tag_autocomplete_inserts_colon_and_suggests_values() {
        let t = tags();
        let items = compute_autocomplete_items("@not:fr", true, &t);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].insert_text, "@not:from:");

        let val_items = compute_autocomplete_items("@not:from:el", true, &t);
        assert_eq!(val_items.len(), 1);
        assert_eq!(val_items[0].insert_text, "@not:from:\"Elena Rostova\" ");
    }
}
