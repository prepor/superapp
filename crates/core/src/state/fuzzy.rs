//! Dependency-free fuzzy matcher and typo-tolerant scorer for Command Launcher search.
//!
//! Combines:
//! 1. An optimal affine-gap DP subsequence scorer (fzy/VS Code/Zed style) rewarding
//!    start-of-string, word boundaries (` `, `·`, `-`, `_`, `/`, `.`, camelCase),
//!    consecutive streaks, exact/prefix/whole-word matches, and compact targets.
//! 2. A word/prefix Damerau-Levenshtein fallback (transpositions, doubled/wrong letters)
//!    for tokens >= 3 chars when strict subsequence matching misses a typo.
//! 3. Weighted multi-field ranking (`title` > `kind + title` > `kind` > `key` > `subtitle`)
//!    supporting multi-word and out-of-order queries.

use std::ops::Range;

const NEG_INF: i32 = i32::MIN / 4;
const MAX_QUERY_CHARS: usize = 64;
const MAX_TARGET_CHARS: usize = 256;

const BASE_MATCH: i32 = 16;
const BOUNDARY_BONUS: i32 = 18;
const START_BONUS: i32 = 14;
const CONSEC_BONUS: i32 = 20;
const CASE_BONUS: i32 = 2;
const GAP_OPEN_PENALTY: i32 = 3;
const GAP_EXT_PENALTY: i32 = 2;
const MIDWORD_JUMP_PENALTY: i32 = 12;
const NON_TYPO_TIER_BONUS: i32 = 160;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuzzyMatch {
    pub score: i32,
    /// Sorted, non-overlapping UTF-8 byte ranges in `target`.
    pub byte_ranges: Vec<Range<usize>>,
}

#[derive(Clone, Copy)]
struct TargetChar {
    byte_start: usize,
    byte_end: usize,
    orig: char,
    lower: char,
    is_boundary: bool,
}

#[inline]
fn fold_char(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

fn prepare_target(target: &str) -> Vec<TargetChar> {
    let mut out = Vec::with_capacity(target.len().min(MAX_TARGET_CHARS));
    let mut prev: Option<char> = None;
    for (byte_start, orig) in target.char_indices().take(MAX_TARGET_CHARS) {
        let is_boundary = match prev {
            None => true,
            Some(p) => {
                !p.is_alphanumeric()
                    || (p.is_lowercase() && orig.is_uppercase())
                    || (p.is_ascii_alphabetic() && orig.is_ascii_digit())
                    || (p.is_ascii_digit() && orig.is_ascii_alphabetic())
            }
        };
        out.push(TargetChar {
            byte_start,
            byte_end: byte_start + orig.len_utf8(),
            orig,
            lower: fold_char(orig),
            is_boundary,
        });
        prev = Some(orig);
    }
    out
}

/// Optimal affine-gap DP subsequence fuzzy matcher returning score + matched UTF-8 byte ranges.
pub fn fuzzy_match(query: &str, target: &str) -> Option<FuzzyMatch> {
    let q_chars: Vec<char> = query.chars().take(MAX_QUERY_CHARS).collect();
    let m = q_chars.len();
    if m == 0 {
        return None;
    }
    let q_lower: Vec<char> = q_chars.iter().map(|&c| fold_char(c)).collect();
    let t_chars = prepare_target(target);
    let n = t_chars.len();
    if m > n {
        return None;
    }

    // Fast linear subsequence check rejects non-matches without allocating DP tables.
    {
        let mut qi = 0usize;
        for tc in &t_chars {
            if tc.lower == q_lower[qi] {
                qi += 1;
                if qi == m {
                    break;
                }
            }
        }
        if qi < m {
            return None;
        }
    }

    let mut m_prev_row = vec![NEG_INF; n];
    let mut m_curr_row = vec![NEG_INF; n];
    let mut back_ptr = vec![0usize; m * n];

    // Row 0: align q[0] against every matching position j in target.
    for (j, tc) in t_chars.iter().enumerate() {
        if tc.lower == q_lower[0] {
            let mut s = BASE_MATCH;
            if tc.is_boundary {
                s += BOUNDARY_BONUS;
            }
            if j == 0 {
                s += START_BONUS;
            }
            if q_chars[0] == tc.orig && q_chars[0].is_uppercase() {
                s += CASE_BONUS;
            }
            // Small leading penalty so earlier words/matches edge out later ones.
            s -= j.min(24) as i32;
            m_prev_row[j] = s;
        }
    }

    // Rows 1..m: optimal alignment with consecutive bonus and affine gap penalty.
    for i in 1..m {
        m_curr_row.fill(NEG_INF);
        let mut gap_score = NEG_INF;
        let mut gap_k = 0usize;

        for (j, tc) in t_chars.iter().enumerate() {
            if tc.lower == q_lower[i] {
                let mut char_val = BASE_MATCH;
                if tc.is_boundary {
                    char_val += BOUNDARY_BONUS;
                }
                if q_chars[i] == tc.orig && q_chars[i].is_uppercase() {
                    char_val += CASE_BONUS;
                }

                let mut best = NEG_INF;
                let mut best_prev = 0usize;

                if j > 0 && m_prev_row[j - 1] > NEG_INF {
                    let cand = m_prev_row[j - 1] + char_val + CONSEC_BONUS;
                    if cand > best {
                        best = cand;
                        best_prev = j - 1;
                    }
                }
                if gap_score > NEG_INF {
                    let midword_pen = if tc.is_boundary {
                        0
                    } else {
                        MIDWORD_JUMP_PENALTY
                    };
                    let cand = gap_score + char_val - midword_pen;
                    if cand > best {
                        best = cand;
                        best_prev = gap_k;
                    }
                }

                if best > NEG_INF {
                    m_curr_row[j] = best;
                    back_ptr[i * n + j] = best_prev;
                }
            }

            // Advance best non-consecutive gap state across t_chars[j] for subsequent positions.
            let skip_cost = if tc.orig.is_alphanumeric() {
                GAP_EXT_PENALTY
            } else {
                0
            };
            let ext = if gap_score > NEG_INF {
                gap_score - skip_cost
            } else {
                NEG_INF
            };
            let open = if j > 0 && m_prev_row[j - 1] > NEG_INF {
                m_prev_row[j - 1] - GAP_OPEN_PENALTY - skip_cost
            } else {
                NEG_INF
            };
            if open >= ext && open > NEG_INF {
                gap_score = open;
                gap_k = j - 1;
            } else {
                gap_score = ext;
            }
        }

        std::mem::swap(&mut m_prev_row, &mut m_curr_row);
    }

    // Pick best ending column for the final query character.
    let mut best_end = None;
    let mut best_score = NEG_INF;
    for (j, &s) in m_prev_row.iter().enumerate() {
        if s > best_score {
            best_score = s;
            best_end = Some(j);
        }
    }
    let mut cur = best_end?;
    if best_score <= NEG_INF / 2 {
        return None;
    }

    // Reconstruct optimal matched character indices.
    let mut matched = vec![0usize; m];
    matched[m - 1] = cur;
    for i in (1..m).rev() {
        cur = back_ptr[i * n + cur];
        matched[i - 1] = cur;
    }

    let first = matched[0];
    let last = matched[m - 1];
    let is_contiguous = last - first + 1 == m;
    let at_word_end = last + 1 == n || !t_chars[last + 1].orig.is_alphanumeric();

    // Reject accidental alphabet-soup matches where a 4+ char token scatters across many
    // unrelated words landing mid-word multiple times (while keeping acronyms & abbreviations).
    if m >= 4 && !is_contiguous {
        let mut non_boundary_jumps = 0usize;
        let mut alnum_skipped = 0usize;
        for w in matched.windows(2) {
            if w[1] > w[0] + 1 {
                if !t_chars[w[1]].is_boundary {
                    non_boundary_jumps += 1;
                }
                for tc in &t_chars[(w[0] + 1)..w[1]] {
                    if tc.orig.is_alphanumeric() {
                        alnum_skipped += 1;
                    }
                }
            }
        }
        if non_boundary_jumps >= 2 && alnum_skipped > m * 2 {
            return None;
        }
    }

    // Structural match quality bonuses + compactness tie-breaker.
    if first == 0 && m == n {
        best_score += 100; // Exact full-field match
    } else if is_contiguous && first == 0 {
        best_score += 48; // Exact prefix match
    } else if is_contiguous && t_chars[first].is_boundary && at_word_end {
        best_score += 42; // Exact whole-word match (e.g. "sent" in "Mail · Sent")
    } else if is_contiguous && t_chars[first].is_boundary {
        best_score += 26; // Contiguous word-prefix match (e.g. "acc" in "Mail Accounts")
    } else if is_contiguous {
        best_score += 12; // Contiguous substring match
    }

    // Mild compactness penalty so shorter exact titles beat long verbose ones.
    best_score -= ((n - m).min(48) as i32) / 4;

    let byte_ranges = indices_to_byte_ranges(&t_chars, &matched);
    Some(FuzzyMatch {
        score: best_score,
        byte_ranges,
    })
}

fn indices_to_byte_ranges(t_chars: &[TargetChar], indices: &[usize]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for &idx in indices {
        let r = t_chars[idx].byte_start..t_chars[idx].byte_end;
        if let Some(prev) = ranges.last_mut()
            && prev.end == r.start
        {
            prev.end = r.end;
        } else {
            ranges.push(r);
        }
    }
    ranges
}

/// Optimal String Alignment (Damerau-Levenshtein) edit distance where adjacent transpositions
/// (`inobx` -> `inbox`, `gamil` -> `gmail`, `arhcive` -> `archive`) count as distance 1.
fn damerau_levenshtein(a: &[char], b: &[char]) -> usize {
    let m = a.len();
    let n = b.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let width = n + 1;
    let mut d = vec![0usize; (m + 1) * width];
    for i in 0..=m {
        d[i * width] = i;
    }
    for (j, cell) in d.iter_mut().enumerate().take(n + 1) {
        *cell = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[(i - 1) * width + j] + 1)
                .min(d[i * width + (j - 1)] + 1)
                .min(d[(i - 1) * width + (j - 1)] + cost);
            if i > 1
                && j > 1
                && a[i - 1] == b[j - 2]
                && a[i - 2] == b[j - 1]
            {
                best = best.min(d[(i - 2) * width + (j - 2)] + 1);
            }
            d[i * width + j] = best;
        }
    }
    d[m * width + n]
}

fn is_single_adjacent_transposition(a: &[char], b: &[char]) -> bool {
    if a.len() != b.len() || a.len() < 2 {
        return false;
    }
    let diffs: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
    diffs.len() == 2
        && diffs[1] == diffs[0] + 1
        && a[diffs[0]] == b[diffs[1]]
        && a[diffs[1]] == b[diffs[0]]
}

/// Word/prefix typo-tolerant matcher (Damerau-Levenshtein distance 1–2) for tokens >= 3 chars.
pub fn typo_match(token: &str, target: &str) -> Option<FuzzyMatch> {
    let q: Vec<char> = token
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(MAX_QUERY_CHARS)
        .map(fold_char)
        .collect();
    let q_len = q.len();
    if q_len < 3 {
        return None;
    }

    let mut best: Option<FuzzyMatch> = None;
    let mut word_idx = 0usize;

    // Scan alphanumeric words in target with exact UTF-8 byte spans.
    let mut iter = target.char_indices().peekable();
    while let Some(&(w_start, ch)) = iter.peek() {
        if !ch.is_alphanumeric() {
            iter.next();
            continue;
        }
        let mut w_end = w_start;
        let mut word: Vec<char> = Vec::new();
        while let Some(&(pos, c)) = iter.peek() {
            if !c.is_alphanumeric() {
                break;
            }
            w_end = pos + c.len_utf8();
            if word.len() < MAX_TARGET_CHARS {
                word.push(fold_char(c));
            }
            iter.next();
        }

        if word.len() >= 3 {
            let mut word_best_dist: Option<usize> = None;

            // 1. Compare against full word if lengths are close.
            let len_diff = word.len().abs_diff(q_len);
            let max_full_dist = if q_len >= 6 || (q_len == 5 && word[0] == q[0]) {
                2
            } else {
                1
            };
            if len_diff <= max_full_dist {
                let d = damerau_levenshtein(&q, &word);
                let allowed = if q_len == 3 {
                    d == 1 && (word[0] == q[0] || is_single_adjacent_transposition(&q, &word))
                } else {
                    d <= max_full_dist
                };
                if allowed {
                    word_best_dist = Some(d);
                }
            }

            // 2. Compare against word prefix (e.g. "inob" -> "inbox", "acocu" -> "accounts").
            if word.len() > q_len && word_best_dist != Some(1) {
                for pref_len in [q_len, (q_len + 1).min(word.len())] {
                    let pref = &word[..pref_len];
                    let d = damerau_levenshtein(&q, pref);
                    let allowed = if q_len == 3 {
                        d == 1 && (pref[0] == q[0] || is_single_adjacent_transposition(&q, pref))
                    } else {
                        d <= 1
                    };
                    if allowed && word_best_dist.is_none_or(|prev| d < prev) {
                        word_best_dist = Some(d);
                    }
                }
            }

            if let Some(dist) = word_best_dist {
                let mut score = 48 - (dist as i32) * 14;
                if word_idx == 0 {
                    score += 10;
                }
                if word[0] == q[0] {
                    score += 6;
                }
                score -= (word_idx.min(8) as i32) * 2;

                let replace = best.as_ref().is_none_or(|b| score > b.score);
                if replace {
                    best = Some(FuzzyMatch {
                        score,
                        byte_ranges: std::iter::once(w_start..w_end).collect(),
                    });
                }
            }
        }
        word_idx += 1;
    }

    best
}

fn consider_match(
    best: &mut Option<i32>,
    raw: Option<FuzzyMatch>,
    min_raw: i32,
    weight: i32,
    field_bonus: i32,
    is_typo: bool,
) {
    if let Some(m) = raw
        && m.score >= min_raw
    {
        let tier = if is_typo { 0 } else { NON_TYPO_TIER_BONUS };
        let total = tier + field_bonus + m.score * weight;
        if best.is_none_or(|prev| total > prev) {
            *best = Some(total);
        }
    }
}

fn score_token_against_fields(
    token: &str,
    title: &str,
    kind_and_title: &str,
    kind_label: &str,
    key_display: &str,
    subtitle: &str,
) -> Option<i32> {
    let tok_chars = token.chars().count();
    let min_primary = if tok_chars <= 1 { 10 } else { 20 };
    let min_subtitle = if tok_chars <= 1 { 35 } else { 50 };

    let mut best: Option<i32> = None;

    // Tier 1: Subsequence fuzzy match across all fields (title prioritized, without allowing
    // wildly scattered title noise to beat exact whole-word subtitle matches).
    let title_fuzzy = fuzzy_match(token, title);
    let title_matched = title_fuzzy.as_ref().is_some_and(|m| m.score >= min_primary);
    consider_match(&mut best, title_fuzzy, min_primary, 2, 95, false);
    consider_match(
        &mut best,
        fuzzy_match(token, kind_and_title),
        min_primary,
        2,
        55,
        false,
    );
    consider_match(&mut best, fuzzy_match(token, kind_label), min_primary, 2, 40, false);
    consider_match(&mut best, fuzzy_match(token, key_display), min_primary, 2, 20, false);
    consider_match(&mut best, fuzzy_match(token, subtitle), min_subtitle, 1, 0, false);

    // Tier 2: Typo-tolerant fallback.
    // Always evaluate title typos when title missed subsequence (so e.g. "inobx" -> "Inbox"
    // beats accidental subtitle matches), and fall back to other fields when nothing matched.
    if !title_matched {
        consider_match(&mut best, typo_match(token, title), 1, 3, 95, true);
    }
    if best.is_none() {
        consider_match(&mut best, typo_match(token, kind_label), 1, 2, 40, true);
        consider_match(&mut best, typo_match(token, key_display), 1, 2, 20, true);
        consider_match(&mut best, typo_match(token, subtitle), 1, 1, 0, true);
    }

    best
}

/// Scores a launcher catalog entry against `query`. Returns `None` if it does not match.
pub fn score_launcher_entry(
    query: &str,
    title: &str,
    kind_label: &str,
    key_display: &str,
    subtitle: &str,
    is_existing: bool,
) -> Option<i32> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Some(0);
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.is_empty() {
        return Some(0);
    }

    let kind_and_title = format!("{kind_label} {title}");
    let mut total_score = 0i32;

    if tokens.len() == 1 {
        total_score = score_token_against_fields(
            tokens[0],
            title,
            &kind_and_title,
            kind_label,
            key_display,
            subtitle,
        )?;
    } else {
        // Every whitespace-separated token must match at least one field.
        for tok in &tokens {
            let tok_score = score_token_against_fields(
                tok,
                title,
                &kind_and_title,
                kind_label,
                key_display,
                subtitle,
            )?;
            total_score = total_score.saturating_add(tok_score);
        }
        // Extra in-order phrase coherence bonus when the full query aligns in order.
        let compact: String = tokens.concat();
        if fuzzy_match(&compact, title).is_some() || fuzzy_match(trimmed, title).is_some() {
            total_score = total_score.saturating_add(70);
        } else if fuzzy_match(&compact, &kind_and_title).is_some()
            || fuzzy_match(trimmed, &kind_and_title).is_some()
        {
            total_score = total_score.saturating_add(35);
        }
    }

    // Subtle tie-breaker favoring already-open workspace panels without overriding text relevance.
    if is_existing {
        total_score = total_score.saturating_add(12);
    }

    Some(total_score)
}

/// Computes merged, sorted, non-overlapping UTF-8 byte ranges in `text` matching `query`
/// (used by UI shells to subtly emphasize fuzzy-matched characters in Launcher rows).
pub fn fuzzy_match_ranges(query: &str, text: &str) -> Vec<Range<usize>> {
    let trimmed = query.trim();
    if trimmed.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let mut all: Vec<Range<usize>> = Vec::new();

    if tokens.len() == 1 {
        if let Some(m) = fuzzy_match(tokens[0], text).or_else(|| typo_match(tokens[0], text)) {
            all = m.byte_ranges;
        }
    } else {
        for tok in tokens {
            if let Some(m) = fuzzy_match(tok, text).or_else(|| typo_match(tok, text)) {
                all.extend(m.byte_ranges);
            }
        }
    }

    if all.len() <= 1 {
        return all;
    }
    all.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(all.len());
    for r in all {
        if let Some(prev) = merged.last_mut()
            && r.start <= prev.end
        {
            prev.end = prev.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dp_aligns_word_boundaries_over_earlier_mid_word_chars() {
        let m = fuzzy_match("ed", "New Email Draft").expect("should match");
        let matched: Vec<&str> = m
            .byte_ranges
            .iter()
            .map(|r| &"New Email Draft"[r.clone()])
            .collect();
        assert_eq!(matched, vec!["E", "D"]);

        let boundary = fuzzy_match("ms", "Mail · Sent").unwrap().score;
        let mid_word = fuzzy_match("ms", "Milestones").unwrap().score;
        assert!(
            boundary > mid_word,
            "acronym boundary match ({boundary}) must beat mid-word match ({mid_word})"
        );
    }

    #[test]
    fn utf8_multibyte_ranges_are_sorted_non_overlapping_and_valid_boundaries() {
        let title = "Mail · Sent — Café";
        for q in ["ms", "sent mail", "cafe", "mail cafe", "snet"] {
            let ranges = fuzzy_match_ranges(q, title);
            let mut prev_end = 0;
            for r in &ranges {
                assert!(title.is_char_boundary(r.start));
                assert!(title.is_char_boundary(r.end));
                assert!(r.start < r.end);
                assert!(r.start >= prev_end, "ranges must be sorted & non-overlapping");
                prev_end = r.end;
            }
        }
    }
}
