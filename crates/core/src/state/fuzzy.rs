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

/// Zero-allocation fast subsequence rejection check before allocating `TargetChar` or DP tables.
#[inline]
fn is_subsequence_folded(q_lower: &[char], target: &str) -> bool {
    let m = q_lower.len();
    if m == 0 || target.len() < m {
        return false;
    }
    if target.is_ascii() && q_lower.iter().all(char::is_ascii) {
        let mut qi = 0usize;
        let bytes = target.as_bytes();
        let cap = bytes.len().min(MAX_TARGET_CHARS);
        for &b in &bytes[..cap] {
            if b.to_ascii_lowercase() as char == q_lower[qi] {
                qi += 1;
                if qi == m {
                    return true;
                }
            }
        }
        return false;
    }
    let mut qi = 0usize;
    for ch in target.chars().take(MAX_TARGET_CHARS) {
        if fold_char(ch) == q_lower[qi] {
            qi += 1;
            if qi == m {
                return true;
            }
        }
    }
    false
}

/// Zero-allocation subsequence check across `"{a} {b}"` without formatting a `String`.
#[inline]
fn is_subsequence_pair(q_lower: &[char], a: &str, b: &str) -> bool {
    let m = q_lower.len();
    if m == 0 {
        return false;
    }
    let mut qi = 0usize;
    let mut seen = 0usize;
    for ch in a
        .chars()
        .chain(std::iter::once(' '))
        .chain(b.chars())
        .take(MAX_TARGET_CHARS)
    {
        seen += 1;
        if fold_char(ch) == q_lower[qi] {
            qi += 1;
            if qi == m {
                return true;
            }
        }
    }
    let _ = seen;
    false
}

fn fuzzy_match_core(
    q_chars: &[char],
    q_lower: &[char],
    target: &str,
    want_ranges: bool,
) -> Option<(i32, Vec<Range<usize>>)> {
    let m = q_chars.len();
    if m == 0 || !is_subsequence_folded(q_lower, target) {
        return None;
    }
    let t_chars = prepare_target(target);
    let n = t_chars.len();
    if m > n {
        return None;
    }

    let mut m_prev_row = [NEG_INF; MAX_TARGET_CHARS];
    let mut m_curr_row = [NEG_INF; MAX_TARGET_CHARS];
    let mut back_ptr = vec![0u16; m * n];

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
        m_curr_row[..n].fill(NEG_INF);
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
                    back_ptr[i * n + j] = best_prev as u16;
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
    for (j, &s) in m_prev_row[..n].iter().enumerate() {
        if s > best_score {
            best_score = s;
            best_end = Some(j);
        }
    }
    let mut cur = best_end?;
    if best_score <= NEG_INF / 2 {
        return None;
    }

    // Reconstruct optimal matched character indices (stack-allocated up to MAX_QUERY_CHARS).
    let mut matched = [0usize; MAX_QUERY_CHARS];
    matched[m - 1] = cur;
    for i in (1..m).rev() {
        cur = back_ptr[i * n + cur] as usize;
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
        for w in matched[..m].windows(2) {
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

    let byte_ranges = if want_ranges {
        indices_to_byte_ranges(&t_chars, &matched[..m])
    } else {
        Vec::new()
    };
    Some((best_score, byte_ranges))
}

/// Optimal affine-gap DP subsequence fuzzy matcher returning score + matched UTF-8 byte ranges.
pub fn fuzzy_match(query: &str, target: &str) -> Option<FuzzyMatch> {
    let q_chars: Vec<char> = query.chars().take(MAX_QUERY_CHARS).collect();
    if q_chars.is_empty() {
        return None;
    }
    let q_lower: Vec<char> = q_chars.iter().map(|&c| fold_char(c)).collect();
    let (score, byte_ranges) = fuzzy_match_core(&q_chars, &q_lower, target, true)?;
    Some(FuzzyMatch { score, byte_ranges })
}

#[inline]
fn fuzzy_score_prepared(q_chars: &[char], q_lower: &[char], target: &str) -> Option<i32> {
    fuzzy_match_core(q_chars, q_lower, target, false).map(|(score, _)| score)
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

/// Zero-allocation Optimal String Alignment (Damerau-Levenshtein) with early exit when
/// distance exceeds `max_dist` (1 or 2).
fn damerau_levenshtein_bounded(a: &[char], b: &[char], max_dist: usize) -> Option<usize> {
    let m = a.len();
    let n = b.len();
    if m.abs_diff(n) > max_dist {
        return None;
    }
    if m == 0 {
        return (n <= max_dist).then_some(n);
    }
    if n == 0 {
        return (m <= max_dist).then_some(m);
    }
    // Necessary O(1) prefix-overlap prefilters (zero false negatives for d <= 1 and d <= 2).
    if max_dist == 1 && m >= 2 && n >= 2 {
        if a[0] != b[0] && a[1] != b[1] && a[0] != b[1] && a[1] != b[0] {
            return None;
        }
    } else if max_dist == 2 && m >= 3 && n >= 3 {
        let overlaps = a[..3].iter().any(|ac| b[..3].contains(ac));
        if !overlaps {
            return None;
        }
    }
    const STACK_COLS: usize = MAX_QUERY_CHARS + 4;
    if n + 1 > STACK_COLS {
        return None;
    }
    let mut prev2 = [0u8; STACK_COLS];
    let mut prev1 = [0u8; STACK_COLS];
    let mut curr = [0u8; STACK_COLS];
    for (j, cell) in prev1.iter_mut().enumerate().take(n + 1) {
        *cell = j as u8;
    }
    let max_u8 = max_dist as u8;
    for i in 1..=m {
        curr[0] = i as u8;
        let mut row_min = curr[0];
        for j in 1..=n {
            let cost = u8::from(a[i - 1] != b[j - 1]);
            let mut best = (prev1[j].saturating_add(1))
                .min(curr[j - 1].saturating_add(1))
                .min(prev1[j - 1].saturating_add(cost));
            if i > 1
                && j > 1
                && a[i - 1] == b[j - 2]
                && a[i - 2] == b[j - 1]
            {
                best = best.min(prev2[j - 2].saturating_add(1));
            }
            curr[j] = best;
            if best < row_min {
                row_min = best;
            }
        }
        if row_min > max_u8 {
            return None;
        }
        prev2[..=n].copy_from_slice(&prev1[..=n]);
        prev1[..=n].copy_from_slice(&curr[..=n]);
    }
    let d = prev1[n] as usize;
    (d <= max_dist).then_some(d)
}

fn is_single_adjacent_transposition(a: &[char], b: &[char]) -> bool {
    if a.len() != b.len() || a.len() < 2 {
        return false;
    }
    let mut first_diff: Option<usize> = None;
    let mut diff_count = 0usize;
    for i in 0..a.len() {
        if a[i] != b[i] {
            if first_diff.is_none() {
                first_diff = Some(i);
            }
            diff_count += 1;
            if diff_count > 2 {
                return false;
            }
        }
    }
    let Some(i0) = first_diff else {
        return false;
    };
    diff_count == 2 && i0 + 1 < a.len() && a[i0] == b[i0 + 1] && a[i0 + 1] == b[i0]
}

fn typo_match_prepared(q: &[char], target: &str) -> Option<(i32, Range<usize>)> {
    let q_len = q.len();
    if q_len < 3 {
        return None;
    }

    let mut best: Option<(i32, Range<usize>)> = None;
    let mut word_idx = 0usize;
    let mut word_buf = ['\0'; MAX_QUERY_CHARS + 4];

    // Scan alphanumeric words in target with exact UTF-8 byte spans (zero heap allocations).
    let mut iter = target.char_indices().peekable();
    while let Some(&(w_start, ch)) = iter.peek() {
        if !ch.is_alphanumeric() {
            iter.next();
            continue;
        }
        let mut w_end = w_start;
        let mut word_len = 0usize;
        while let Some(&(pos, c)) = iter.peek() {
            if !c.is_alphanumeric() {
                break;
            }
            w_end = pos + c.len_utf8();
            if word_len < word_buf.len() {
                word_buf[word_len] = fold_char(c);
            }
            word_len += 1;
            iter.next();
        }

        if word_len >= 3 {
            let captured = word_len.min(word_buf.len());
            let word = &word_buf[..captured];
            let mut word_best_dist: Option<usize> = None;

            // 1. Compare against full word if lengths are close.
            let len_diff = word_len.abs_diff(q_len);
            let max_full_dist = if q_len >= 6 || (q_len == 5 && word[0] == q[0]) {
                2
            } else {
                1
            };
            if len_diff <= max_full_dist
                && word_len == captured
                && let Some(d) = damerau_levenshtein_bounded(q, word, max_full_dist)
            {
                let allowed = if q_len == 3 {
                    d == 1 && (word[0] == q[0] || is_single_adjacent_transposition(q, word))
                } else {
                    d <= max_full_dist
                };
                if allowed {
                    word_best_dist = Some(d);
                }
            }

            // 2. Compare against word prefix (e.g. "inob" -> "inbox", "acocu" -> "accounts").
            if word_len > q_len && word_best_dist != Some(1) {
                for pref_len in [q_len, (q_len + 1).min(captured)] {
                    if pref_len > captured {
                        continue;
                    }
                    let pref = &word[..pref_len];
                    if let Some(d) = damerau_levenshtein_bounded(q, pref, 1) {
                        let allowed = if q_len == 3 {
                            d == 1
                                && (pref[0] == q[0] || is_single_adjacent_transposition(q, pref))
                        } else {
                            d <= 1
                        };
                        if allowed && word_best_dist.is_none_or(|prev| d < prev) {
                            word_best_dist = Some(d);
                        }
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

                if best.as_ref().is_none_or(|(b_score, _)| score > *b_score) {
                    best = Some((score, w_start..w_end));
                }
            }
        }
        word_idx += 1;
    }

    best
}

/// Word/prefix typo-tolerant matcher (Damerau-Levenshtein distance 1–2) for tokens >= 3 chars.
pub fn typo_match(token: &str, target: &str) -> Option<FuzzyMatch> {
    let q: Vec<char> = token
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(MAX_QUERY_CHARS)
        .map(fold_char)
        .collect();
    let (score, range) = typo_match_prepared(&q, target)?;
    Some(FuzzyMatch {
        score,
        byte_ranges: vec![range],
    })
}

fn consider_score(
    best: &mut Option<i32>,
    raw: Option<i32>,
    min_raw: i32,
    weight: i32,
    field_bonus: i32,
    is_typo: bool,
) {
    if let Some(score) = raw
        && score >= min_raw
    {
        let tier = if is_typo { 0 } else { NON_TYPO_TIER_BONUS };
        let total = tier + field_bonus + score * weight;
        if best.is_none_or(|prev| total > prev) {
            *best = Some(total);
        }
    }
}

struct PreparedToken {
    chars: Vec<char>,
    lower: Vec<char>,
    alnum_lower: Vec<char>,
    min_primary: i32,
    min_subtitle: i32,
}

impl PreparedToken {
    fn new(token: &str) -> Self {
        let chars: Vec<char> = token.chars().take(MAX_QUERY_CHARS).collect();
        let lower: Vec<char> = chars.iter().map(|&c| fold_char(c)).collect();
        let alnum_lower: Vec<char> = lower
            .iter()
            .copied()
            .filter(|c| c.is_alphanumeric())
            .collect();
        let tok_chars = chars.len();
        Self {
            chars,
            lower,
            alnum_lower,
            min_primary: if tok_chars <= 1 { 10 } else { 20 },
            min_subtitle: if tok_chars <= 1 { 35 } else { 50 },
        }
    }
}

/// Pre-tokenized and case-folded launcher query reused across all catalog candidates & mail threads
/// so `launcher_results()` never re-splits or re-folds the query per item.
pub(crate) struct PreparedQuery {
    tokens: Vec<PreparedToken>,
    compact_chars: Vec<char>,
    compact_lower: Vec<char>,
    trimmed_chars: Vec<char>,
    trimmed_lower: Vec<char>,
}

impl PreparedQuery {
    pub(crate) fn new(query: &str) -> Option<Self> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return None;
        }
        let tokens: Vec<PreparedToken> = trimmed
            .split_whitespace()
            .map(PreparedToken::new)
            .collect();
        if tokens.is_empty() {
            return None;
        }
        let (compact_chars, compact_lower, trimmed_chars, trimmed_lower) = if tokens.len() > 1 {
            let mut cc = Vec::new();
            for t in &tokens {
                cc.extend_from_slice(&t.chars);
                if cc.len() >= MAX_QUERY_CHARS {
                    cc.truncate(MAX_QUERY_CHARS);
                    break;
                }
            }
            let cl: Vec<char> = cc.iter().map(|&c| fold_char(c)).collect();
            let tc: Vec<char> = trimmed.chars().take(MAX_QUERY_CHARS).collect();
            let tl: Vec<char> = tc.iter().map(|&c| fold_char(c)).collect();
            (cc, cl, tc, tl)
        } else {
            (Vec::new(), Vec::new(), Vec::new(), Vec::new())
        };
        Some(Self {
            tokens,
            compact_chars,
            compact_lower,
            trimmed_chars,
            trimmed_lower,
        })
    }

    pub(crate) fn has_typo_eligible_token(&self) -> bool {
        self.tokens.iter().any(|t| t.alnum_lower.len() >= 3)
    }
}

fn score_token_against_fields_prepared(
    tok: &PreparedToken,
    title: &str,
    kind_label: &str,
    key_display: &str,
    subtitle: &str,
    allow_typo: bool,
) -> Option<i32> {
    let mut best: Option<i32> = None;

    let title_fuzzy = fuzzy_score_prepared(&tok.chars, &tok.lower, title);
    let title_matched = title_fuzzy.is_some_and(|s| s >= tok.min_primary);
    consider_score(&mut best, title_fuzzy, tok.min_primary, 2, 95, false);

    // Only allocate `"{kind_label} {title}"` when the pair actually contains the token subsequence!
    if is_subsequence_pair(&tok.lower, kind_label, title) {
        let kind_and_title = format!("{kind_label} {title}");
        consider_score(
            &mut best,
            fuzzy_score_prepared(&tok.chars, &tok.lower, &kind_and_title),
            tok.min_primary,
            2,
            55,
            false,
        );
    }
    consider_score(
        &mut best,
        fuzzy_score_prepared(&tok.chars, &tok.lower, kind_label),
        tok.min_primary,
        2,
        40,
        false,
    );
    consider_score(
        &mut best,
        fuzzy_score_prepared(&tok.chars, &tok.lower, key_display),
        tok.min_primary,
        2,
        20,
        false,
    );
    consider_score(
        &mut best,
        fuzzy_score_prepared(&tok.chars, &tok.lower, subtitle),
        tok.min_subtitle,
        1,
        0,
        false,
    );

    if allow_typo && tok.alnum_lower.len() >= 3 {
        if !title_matched {
            consider_score(
                &mut best,
                typo_match_prepared(&tok.alnum_lower, title).map(|(s, _)| s),
                1,
                3,
                95,
                true,
            );
        }
        if best.is_none() {
            consider_score(
                &mut best,
                typo_match_prepared(&tok.alnum_lower, kind_label).map(|(s, _)| s),
                1,
                2,
                40,
                true,
            );
            consider_score(
                &mut best,
                typo_match_prepared(&tok.alnum_lower, key_display).map(|(s, _)| s),
                1,
                2,
                20,
                true,
            );
            consider_score(
                &mut best,
                typo_match_prepared(&tok.alnum_lower, subtitle).map(|(s, _)| s),
                1,
                1,
                0,
                true,
            );
        }
    }

    best
}

pub(crate) fn score_launcher_entry_prepared(
    pq: &PreparedQuery,
    title: &str,
    kind_label: &str,
    key_display: &str,
    subtitle: &str,
    is_existing: bool,
    allow_typo: bool,
) -> Option<i32> {
    let mut total_score = 0i32;
    if pq.tokens.len() == 1 {
        total_score = score_token_against_fields_prepared(
            &pq.tokens[0],
            title,
            kind_label,
            key_display,
            subtitle,
            allow_typo,
        )?;
    } else {
        for tok in &pq.tokens {
            let tok_score = score_token_against_fields_prepared(
                tok,
                title,
                kind_label,
                key_display,
                subtitle,
                allow_typo,
            )?;
            total_score = total_score.saturating_add(tok_score);
        }
        if is_subsequence_folded(&pq.compact_lower, title)
            && fuzzy_score_prepared(&pq.compact_chars, &pq.compact_lower, title).is_some()
            || (is_subsequence_folded(&pq.trimmed_lower, title)
                && fuzzy_score_prepared(&pq.trimmed_chars, &pq.trimmed_lower, title).is_some())
        {
            total_score = total_score.saturating_add(70);
        } else if is_subsequence_pair(&pq.compact_lower, kind_label, title)
            || is_subsequence_pair(&pq.trimmed_lower, kind_label, title)
        {
            let kind_and_title = format!("{kind_label} {title}");
            if fuzzy_score_prepared(&pq.compact_chars, &pq.compact_lower, &kind_and_title).is_some()
                || fuzzy_score_prepared(&pq.trimmed_chars, &pq.trimmed_lower, &kind_and_title)
                    .is_some()
            {
                total_score = total_score.saturating_add(35);
            }
        }
    }

    if is_existing {
        total_score = total_score.saturating_add(12);
    }
    Some(total_score)
}

/// Zero-allocation mail thread scorer for streaming over thousands of hydrated threads without
/// formatting subtitles, cloning strings, or running typo Damerau-Levenshtein on opaque thread IDs.
pub(crate) fn score_mail_thread_prepared(
    pq: &PreparedQuery,
    subject: &str,
    from_name: &str,
    from_email: &str,
    folder_title: &str,
    is_existing: bool,
    allow_typo: bool,
) -> Option<i32> {
    let mut total_score = 0i32;
    for tok in &pq.tokens {
        let mut best: Option<i32> = None;
        let subj_fuzzy = fuzzy_score_prepared(&tok.chars, &tok.lower, subject);
        let subj_matched = subj_fuzzy.is_some_and(|s| s >= tok.min_primary);
        consider_score(&mut best, subj_fuzzy, tok.min_primary, 2, 95, false);
        consider_score(
            &mut best,
            fuzzy_score_prepared(&tok.chars, &tok.lower, from_name),
            tok.min_subtitle,
            1,
            15,
            false,
        );
        consider_score(
            &mut best,
            fuzzy_score_prepared(&tok.chars, &tok.lower, from_email),
            tok.min_subtitle,
            1,
            5,
            false,
        );
        consider_score(
            &mut best,
            fuzzy_score_prepared(&tok.chars, &tok.lower, folder_title),
            tok.min_subtitle,
            1,
            0,
            false,
        );
        consider_score(
            &mut best,
            fuzzy_score_prepared(&tok.chars, &tok.lower, "Thread"),
            tok.min_primary,
            2,
            40,
            false,
        );

        if allow_typo && tok.alnum_lower.len() >= 3 {
            if !subj_matched {
                consider_score(
                    &mut best,
                    typo_match_prepared(&tok.alnum_lower, subject).map(|(s, _)| s),
                    1,
                    3,
                    95,
                    true,
                );
            }
            if best.is_none() {
                consider_score(
                    &mut best,
                    typo_match_prepared(&tok.alnum_lower, from_name).map(|(s, _)| s),
                    1,
                    1,
                    10,
                    true,
                );
            }
        }

        total_score = total_score.saturating_add(best?);
    }

    if pq.tokens.len() > 1
        && (is_subsequence_folded(&pq.compact_lower, subject)
            && fuzzy_score_prepared(&pq.compact_chars, &pq.compact_lower, subject).is_some()
            || is_subsequence_folded(&pq.trimmed_lower, subject)
                && fuzzy_score_prepared(&pq.trimmed_chars, &pq.trimmed_lower, subject).is_some())
    {
        total_score = total_score.saturating_add(70);
    }

    if is_existing {
        total_score = total_score.saturating_add(12);
    }
    Some(total_score)
}

/// Scores a launcher catalog entry against `query`. Returns `None` if it does not match.
#[allow(dead_code)]
pub fn score_launcher_entry(
    query: &str,
    title: &str,
    kind_label: &str,
    key_display: &str,
    subtitle: &str,
    is_existing: bool,
) -> Option<i32> {
    let Some(pq) = PreparedQuery::new(query) else {
        return Some(0);
    };
    score_launcher_entry_prepared(&pq, title, kind_label, key_display, subtitle, is_existing, true)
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
