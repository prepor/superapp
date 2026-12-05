//! Panel primitives: identity, width bounds, actions, context provenance, and local undo.

use crate::ui::{Tone, UiDocument};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PanelId(pub u64);

/// Canonical panel identity (`kind` + `arg`), e.g. `mail.thread / thr-101`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PanelKey {
    pub kind: String,
    pub arg: String,
}

impl PanelKey {
    pub fn new(kind: impl Into<String>, arg: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            arg: arg.into(),
        }
    }

    pub fn display(&self) -> String {
        if self.arg.is_empty() {
            self.kind.clone()
        } else {
            format!("{}({})", self.kind, self.arg)
        }
    }
}

/// Panel maximum width in 12-unit screen space. Always clamped to `4..=12`
/// (minimum 1/3 screen, maximum full screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct PanelWidth(u8);

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for PanelWidth {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = <u8 as serde::Deserialize>::deserialize(deserializer)?;
        Ok(Self::new(raw))
    }
}

impl PanelWidth {
    pub const MIN: u8 = 4;
    pub const MAX: u8 = 12;

    pub fn new(units: u8) -> Self {
        Self(units.clamp(Self::MIN, Self::MAX))
    }

    pub fn units(self) -> u8 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PanelAction {
    pub id: String,
    pub label: String,
    pub shortcut: Option<String>,
    pub preview_shortcut: Option<String>,
    pub tone: Tone,
    pub enabled: bool,
    pub description: String,
}

impl PanelAction {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            shortcut: None,
            preview_shortcut: None,
            tone: Tone::Neutral,
            enabled: true,
            description: String::new(),
        }
    }

    pub fn shortcut(mut self, key: impl Into<String>) -> Self {
        self.shortcut = Some(key.into());
        self
    }

    pub fn preview_shortcut(mut self, key: impl Into<String>) -> Self {
        self.preview_shortcut = Some(key.into());
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SqlQuery {
    pub name: String,
    pub sql: String,
    pub rows_returned: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PanelRef {
    pub id: PanelId,
    pub key: PanelKey,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ChildRef {
    pub id: PanelId,
    pub key: PanelKey,
    pub title: String,
    pub is_preview: bool,
}

/// Optional domain-specific Markdown section appended to `PanelContext` (e.g., Terminal output tail).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PanelContextSection {
    pub heading: String,
    pub body_markdown: String,
}

/// Complete provenance and introspection record for a Panel.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PanelContext {
    pub panel_id: PanelId,
    pub key: PanelKey,
    pub kind_label: String,
    pub title: String,
    pub about: String,
    pub width_units: u8,
    pub parent: Option<PanelRef>,
    pub child: Option<ChildRef>,
    pub sql_queries: Vec<SqlQuery>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub extra_sections: Vec<PanelContextSection>,
    pub available_actions: Vec<PanelAction>,
}

pub const PANEL_CONTEXT_HEADER_PREFIX: &str = "superapp-panel: ";

/// Formats the machine-readable first line embedded in copied Panel Context Markdown so pasting
/// it into an Agent chat composer turns it automatically into a panel context pill.
pub fn format_panel_context_header(key: &PanelKey) -> String {
    format!(
        "{}{} {}",
        PANEL_CONTEXT_HEADER_PREFIX,
        key.kind,
        escape_json_string(&key.arg)
    )
}

/// Parses a `superapp-panel: <kind> "<escaped-arg>"` header from the **first line** of pasted text.
/// Returns `None` for any ordinary prose or malformed header so normal pastes stay text.
pub fn parse_panel_context_header(text: &str) -> Option<PanelKey> {
    let first_line = text.lines().next()?.trim_end_matches('\r');
    let rest = first_line.strip_prefix(PANEL_CONTEXT_HEADER_PREFIX)?;
    let (kind, arg_raw) = rest.split_once(' ')?;
    let kind = kind.trim();
    if kind.is_empty()
        || !kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    {
        return None;
    }
    let arg = unescape_json_string(arg_raw.trim())?;
    Some(PanelKey::new(kind, arg))
}

fn escape_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn unescape_json_string(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            if (ch as u32) < 0x20 {
                return None;
            }
            out.push(ch);
            continue;
        }
        match chars.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000c}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let mut hex = String::with_capacity(4);
                for _ in 0..4 {
                    hex.push(chars.next()?);
                }
                let code = u32::from_str_radix(&hex, 16).ok()?;
                out.push(char::from_u32(code)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

impl PanelContext {
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str(&format_panel_context_header(&self.key));
        out.push_str("\n\n");
        out.push_str(&format!("# Panel Context: {}\n\n", self.title));
        out.push_str(&format!("- **Identity**: `{}` (id #{})\n", self.key.display(), self.panel_id.0));
        out.push_str(&format!("- **Kind**: {}\n", self.kind_label));
        out.push_str(&format!("- **About**: {}\n", self.about));
        out.push_str(&format!("- **Max Width**: {}/12 units\n", self.width_units));
        match &self.parent {
            Some(p) => out.push_str(&format!("- **Parent**: {} (`{}`)\n", p.title, p.key.display())),
            None => out.push_str("- **Parent**: _none (hierarchy root)_\n"),
        }
        match &self.child {
            Some(c) => out.push_str(&format!(
                "- **Child**: {} (`{}`){}\n",
                c.title,
                c.key.display(),
                if c.is_preview { " [in preview]" } else { "" }
            )),
            None => out.push_str("- **Child**: _none_\n"),
        }

        out.push_str("\n## SQL Queries\n");
        if self.sql_queries.is_empty() {
            out.push_str("_No SQL queries recorded._\n");
        } else {
            for q in &self.sql_queries {
                out.push_str(&format!(
                    "\n### {} ({} rows)\n```sql\n{}\n```\n",
                    q.name, q.rows_returned, q.sql
                ));
            }
        }

        for sec in &self.extra_sections {
            out.push_str(&format!("\n## {}\n{}", sec.heading, sec.body_markdown));
            if !sec.body_markdown.ends_with('\n') {
                out.push('\n');
            }
        }

        out.push_str("\n## Available Actions\n");
        if self.available_actions.is_empty() {
            out.push_str("_No actions._\n");
        } else {
            for act in &self.available_actions {
                let key = match (act.shortcut.as_deref(), act.preview_shortcut.as_deref()) {
                    (Some(s), Some(p)) if s == p => format!(" [`{}`]", s),
                    (Some(s), Some(p)) => format!(" [`{}` / preview `{}`]", s, p),
                    (Some(s), None) => format!(" [`{}`]", s),
                    (None, Some(p)) => format!(" [preview `{}`]", p),
                    (None, None) => String::new(),
                };
                let state = if act.enabled { "" } else { " (disabled)" };
                if act.description.is_empty() {
                    out.push_str(&format!("- **{}**{}{}\n", act.label, key, state));
                } else {
                    out.push_str(&format!(
                        "- **{}**{}{}: {}\n",
                        act.label, key, state, act.description
                    ));
                }
            }
        }
        out
    }
}

/// Panel-local undo/redo stack. Superapp v2 intentionally drops global cross-app undo;
/// only panels where editing semantics apply maintain a local undo history.
#[derive(Clone, Debug)]
pub struct LocalUndoStack<T: Clone + PartialEq> {
    past: Vec<T>,
    present: T,
    future: Vec<T>,
    limit: usize,
}

impl<T: Clone + PartialEq> LocalUndoStack<T> {
    pub fn new(initial: T) -> Self {
        Self {
            past: Vec::new(),
            present: initial,
            future: Vec::new(),
            limit: 64,
        }
    }

    pub fn current(&self) -> &T {
        &self.present
    }

    pub fn commit(&mut self, next: T) {
        if next == self.present {
            return;
        }
        let prev = std::mem::replace(&mut self.present, next);
        self.past.push(prev);
        if self.past.len() > self.limit {
            self.past.remove(0);
        }
        self.future.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        if let Some(prev) = self.past.pop() {
            let cur = std::mem::replace(&mut self.present, prev);
            self.future.push(cur);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(next) = self.future.pop() {
            let cur = std::mem::replace(&mut self.present, next);
            self.past.push(cur);
            true
        } else {
            false
        }
    }

    pub fn undo_depth(&self) -> usize {
        self.past.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.future.len()
    }
}

/// Snapshot of a panel's rendered presentation and metadata.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PanelView {
    pub id: PanelId,
    pub key: PanelKey,
    pub kind_label: String,
    pub eyebrow: String,
    pub title: String,
    pub about: String,
    pub max_width: PanelWidth,
    pub document: UiDocument,
    pub actions: Vec<PanelAction>,
    pub sql_queries: Vec<SqlQuery>,
    pub supports_local_undo: bool,
    pub is_editable: bool,
    /// Rendered QuickJS VM generation for `PanelState::CustomPanel` (`0` for non-custom or loading).
    /// Captured end-to-end by desktop & Android widgets so stale clicks/edits after a hot-reload
    /// are dropped instead of being re-stamped with the new VM generation.
    #[cfg_attr(feature = "serde", serde(default))]
    pub custom_panel_generation: u64,
}

fn percent_decode_url_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_valid_panel_link_kind(kind: &str) -> bool {
    if matches!(
        kind,
        "mail.inbox"
            | "mail.thread"
            | "mail.draft"
            | "mail.accounts"
            | "notes.list"
            | "notes.editor"
            | "accounts.list"
            | "accounts.detail"
            | "accounts.setup"
            | "calendar.grid"
            | "calendar.agenda"
            | "calendar.month"
            | "calendar.event"
            | "calendar.draft"
            | "calendar.availability"
            | "calendar.sources"
            | "rss.articles"
            | "rss.article"
            | "rss.feeds"
            | "rss.add_feed"
            | "rss.import"
            | "sql.tables"
            | "sql.query"
            | "sql.row"
            | "agent.sessions"
            | "agent.session"
            | "agent.settings"
            | "system.effects"
            | "system.history"
            | "custom.panels"
            | "custom.panel_detail"
    ) {
        return true;
    }
    if let Some(slug) = crate::custom_panel_model::transient_custom_panel_slug_from_kind(kind) {
        return crate::custom_panel_model::validate_custom_panel_slug(slug).is_ok();
    }
    if let Some(slug) = crate::custom_panel_model::custom_panel_slug_from_kind(kind) {
        return crate::custom_panel_model::validate_custom_panel_slug(slug).is_ok();
    }
    false
}

/// Parses an internal Superapp panel link emitted in agent replies or custom panel markdown:
/// - `superapp://panel/<kind>`
/// - `superapp://panel/<kind>/<arg>`
/// - `superapp://panel/<kind>?arg=<arg>`
/// - `panel://<kind>` / `panel://<kind>/<arg>` / `panel://<kind>?arg=<arg>`
///
/// Returns a validated `(kind, normalized_arg)` pair ready to construct [`PanelKey`].
pub fn parse_superapp_panel_link(url: &str) -> Option<(String, String)> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return None;
    }
    let rest = if trimmed
        .get(..17)
        .is_some_and(|p| p.eq_ignore_ascii_case("superapp://panel/"))
    {
        &trimmed[17..]
    } else if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("panel://"))
    {
        &trimmed[8..]
    } else {
        return None;
    };
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() {
        return None;
    }

    let (raw_kind, raw_arg) = if let Some(slash) = rest.find('/') {
        (&rest[..slash], Some(&rest[slash + 1..]))
    } else if let Some(qmark) = rest.find('?') {
        let query = &rest[qmark + 1..];
        let arg_val = query.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == "arg").then_some(v)
        });
        (&rest[..qmark], arg_val)
    } else {
        (rest, None)
    };

    let kind = raw_kind.trim().to_ascii_lowercase();
    if kind.is_empty() || kind.len() > 80 || !is_valid_panel_link_kind(&kind) {
        return None;
    }

    let mut arg = raw_arg
        .map(percent_decode_url_component)
        .unwrap_or_default();

    // Normalize empty args for built-in panels with canonical default args so links like
    // `superapp://panel/mail.inbox` focus an already-open `mail.inbox(primary)` panel.
    if arg.is_empty() {
        if let Some(spec) = crate::registry::default_registry()
            .panel_kinds()
            .into_iter()
            .find(|s| s.kind == kind)
            && !spec.default_arg.is_empty()
        {
            arg = spec.default_arg.to_string();
        }
    } else if kind == "agent.session" && arg.bytes().all(|b| b.is_ascii_digit()) {
        // Normalize numeric chat IDs (`superapp://panel/agent.session/5`) to `chat:5`.
        arg = format!("chat:{arg}");
    }

    Some((kind, arg))
}

/// Maximum unique panel links auto-resolved from a single custom panel `ai.ask()` prompt.
pub const MAX_EXTRACTED_PANEL_LINKS: usize = 6;

/// Sensitive configuration/credential panel kinds that must NEVER be auto-attached from inline
/// `superapp://panel/...` links inside `ai.ask()` prompts.
fn is_blocked_ai_panel_link_kind(kind: &str) -> bool {
    matches!(
        kind,
        "agent.settings" | "mail.accounts" | "system.sync" | "system.accounts"
    )
}

/// Extracts unique, validated [`PanelKey`] references from `superapp://panel/...` and `panel://...`
/// links inside a prompt string (both bare URLs and Markdown `[Label](superapp://panel/...)`).
///
/// Security & hygiene rules:
/// - Ignores links inside fenced code blocks (```` ```...``` ````) and inline code spans (`` `...` ``).
/// - Strips trailing sentence/Markdown punctuation (`.`, `,`, `;`, `:`, `)`, `]`, `}`, `'`, `"`, `>`).
/// - Deduplicates in appearance order and caps at [`MAX_EXTRACTED_PANEL_LINKS`] (6).
/// - Excludes sensitive settings/account panel kinds (`agent.settings`, `mail.accounts`, `system.sync`, `system.accounts`).
pub fn extract_superapp_panel_links(text: &str) -> Vec<PanelKey> {
    let mut out: Vec<PanelKey> = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut in_fence = false;
    let mut in_inline_code = false;

    while i < len {
        // Toggle triple-backtick fenced code blocks (not inside inline code).
        if !in_inline_code && i + 3 <= len && &bytes[i..i + 3] == b"```" {
            in_fence = !in_fence;
            i += 3;
            continue;
        }
        if in_fence {
            i += 1;
            continue;
        }
        if bytes[i] == b'`' {
            in_inline_code = !in_inline_code;
            i += 1;
            continue;
        }
        if in_inline_code {
            i += 1;
            continue;
        }

        // Check for `superapp://panel/` or `panel://` at a token boundary using byte slices
        // (UTF-8 safe: never slices `&str` at arbitrary offsets that may split multibyte chars).
        let is_superapp = bytes[i..]
            .get(..17)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"superapp://panel/"));
        let is_short = !is_superapp
            && bytes[i..]
                .get(..8)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"panel://"));
        let prev_ok = i == 0
            || (!bytes[i - 1].is_ascii_alphanumeric()
                && !matches!(bytes[i - 1], b'_' | b'-' | b'/' | b':'));

        if (is_superapp || is_short) && prev_ok {
            let start = i;
            let mut end = i + if is_superapp { 17 } else { 8 };
            while end < len {
                let b = bytes[end];
                if b.is_ascii_whitespace() || matches!(b, b'<' | b'>' | b'"' | b'\'' | b'`' | b')' | b']')
                {
                    break;
                }
                end += 1;
            }
            if let Some(slice) = text.get(start..end) {
                let raw =
                    slice.trim_end_matches(['.', ',', ';', ':', '!', '?', '}', ')', ']']);
                if let Some((kind, arg)) = parse_superapp_panel_link(raw)
                    && !is_blocked_ai_panel_link_kind(&kind)
                {
                    let key = PanelKey::new(kind, arg);
                    if !out.contains(&key) {
                        out.push(key);
                        if out.len() >= MAX_EXTRACTED_PANEL_LINKS {
                            break;
                        }
                    }
                }
            }
            i = end;
            continue;
        }

        if let Some(ch) = text.get(i..).and_then(|s| s.chars().next()) {
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_undo_stack_caps_history_and_clears_redo_on_commit() {
        let mut stack = LocalUndoStack::new(0_usize);
        stack.commit(0); // no-op duplicate
        assert!(!stack.can_undo());

        for i in 1..=80 {
            stack.commit(i);
        }
        assert_eq!(stack.undo_depth(), 64);
        assert_eq!(*stack.current(), 80);

        assert!(stack.undo());
        assert_eq!(*stack.current(), 79);
        assert!(stack.can_redo());

        stack.commit(999);
        assert!(!stack.can_redo());
        assert_eq!(*stack.current(), 999);
    }

    #[test]
    fn panel_context_markdown_omits_dangling_colon_and_includes_preview_shortcut() {
        let ctx = PanelContext {
            panel_id: PanelId(1),
            key: PanelKey::new("mail.thread", "thr-101"),
            kind_label: "Mail Thread".into(),
            title: "Design Review".into(),
            about: "Conversation".into(),
            width_units: 6,
            parent: None,
            child: None,
            sql_queries: Vec::new(),
            extra_sections: Vec::new(),
            available_actions: vec![
                PanelAction::new("thread.archive", "Archive")
                    .shortcut("e")
                    .preview_shortcut("⇧E"),
                PanelAction::new("thread.reply", "Reply")
                    .shortcut("r")
                    .description("Compose reply"),
            ],
        };
        let md = ctx.to_markdown();
        assert!(md.starts_with("superapp-panel: mail.thread \"thr-101\"\n\n"));
        assert_eq!(parse_panel_context_header(&md), Some(ctx.key.clone()));
        assert!(md.contains("- **Archive** [`e` / preview `⇧E`]\n"));
        assert!(!md.contains("Archive`]:"));
        assert!(md.contains("- **Reply** [`r`]: Compose reply\n"));
    }

    #[test]
    fn panel_context_header_roundtrips_and_rejects_plain_text() {
        for key in [
            PanelKey::new("mail.inbox", "primary"),
            PanelKey::new("mail.thread", "fm:ceo@prepor.ru:t:AyCjfDQ4uiPJ"),
            PanelKey::new("files.dir", "~/a \"quoted\" \\path"),
            PanelKey::new("sql.tables", ""),
        ] {
            let hdr = format_panel_context_header(&key);
            assert_eq!(parse_panel_context_header(&hdr), Some(key.clone()));
            let doc = format!("{hdr}\n\n# Panel Context: test\n");
            assert_eq!(parse_panel_context_header(&doc), Some(key));
        }
        for bad in [
            "",
            "hello world",
            "superapp-panel: mail.thread",
            "superapp-panel: mail.thread unquoted",
            "superapp-panel:  \"x\"",
            "first line\nsuperapp-panel: mail.inbox \"primary\"",
        ] {
            assert_eq!(parse_panel_context_header(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn superapp_panel_link_parsing_normalizes_and_validates() {
        assert_eq!(
            parse_superapp_panel_link("superapp://panel/mail.inbox"),
            Some(("mail.inbox".into(), "primary".into()))
        );
        assert_eq!(
            parse_superapp_panel_link("superapp://panel/mail.thread/fm:ceo@prepor.ru:t:T123"),
            Some(("mail.thread".into(), "fm:ceo@prepor.ru:t:T123".into()))
        );
        assert_eq!(
            parse_superapp_panel_link("superapp://panel/custom.inbox-dashboard"),
            Some(("custom.inbox-dashboard".into(), "".into()))
        );
        assert_eq!(
            parse_superapp_panel_link("superapp://panel/custom.transient.spend-1"),
            Some(("custom.transient.spend-1".into(), "".into()))
        );
        assert_eq!(
            parse_superapp_panel_link("superapp://panel/agent.session/42"),
            Some(("agent.session".into(), "chat:42".into()))
        );
        assert_eq!(
            parse_superapp_panel_link("panel://sql.query/threads"),
            Some(("sql.query".into(), "threads".into()))
        );
        assert_eq!(
            parse_superapp_panel_link("superapp://panel/sql.query?arg=my%20table"),
            Some(("sql.query".into(), "my table".into()))
        );

        for bad in [
            "",
            "https://example.com",
            "javascript:alert(1)",
            "superapp://panel/",
            "superapp://panel/unknown.kind/foo",
            "superapp://panel/custom.bad!slug",
            "superapp://panel/custom.-leading",
            "superapp://panel/mail.inbox\n/primary",
        ] {
            assert_eq!(parse_superapp_panel_link(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn extract_superapp_panel_links_resolves_bare_and_markdown_and_skips_code_and_sensitive() {
        let prompt = "Summarize [Thread A](superapp://panel/mail.thread/thr-1) and panel://notes.editor/note-2.\n\
                      Ignore `superapp://panel/mail.thread/in-code` and\n\
                      ```\nsuperapp://panel/notes.editor/in-fence\n```\n\
                      Also block superapp://panel/agent.settings and superapp://panel/mail.accounts and superapp://panel/system.sync.\n\
                      Duplicate superapp://panel/mail.thread/thr-1 and custom superapp://panel/custom.inbox-dash!";
        let keys = extract_superapp_panel_links(prompt);
        assert_eq!(
            keys,
            vec![
                PanelKey::new("mail.thread", "thr-1"),
                PanelKey::new("notes.editor", "note-2"),
                PanelKey::new("custom.inbox-dash", ""),
            ]
        );

        let many: String = (1..=10)
            .map(|n| format!("superapp://panel/notes.editor/n-{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            extract_superapp_panel_links(&many).len(),
            MAX_EXTRACTED_PANEL_LINKS
        );

        // Multibyte UTF-8 prompts (CJK, Cyrillic, emoji) must never panic when slicing!
        assert!(extract_superapp_panel_links("总结今天的邮件").is_empty());
        assert_eq!(
            extract_superapp_panel_links(
                "总结一下 superapp://panel/mail.inbox/all 和 🚀 panel://notes.editor/n-1 Привет"
            ),
            vec![
                PanelKey::new("mail.inbox", "all"),
                PanelKey::new("notes.editor", "n-1"),
            ]
        );
    }
}
