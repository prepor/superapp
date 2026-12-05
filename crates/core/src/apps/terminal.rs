//! Terminal domain app logic inside `superapp-core`:
//! - Pure panel state, title resolution, actions (`Find`, `Clear`, `Restart Shell`),
//!   `PanelContext` sections, Android desktop-only fallback, and deterministic demo shell.

use crate::effects::Effect;
use crate::listview::sanitize_single_line;
use crate::panel::{PanelAction, PanelContextSection, PanelKey, PanelView, PanelWidth};
use crate::terminal_model::{TerminalBrickModel, shorten_terminal_cwd};
use crate::ui::{Brick, Tone, UiDocument};

use super::store::DemoStore;
use super::{ActionOutcome, PanelInstance, PanelState};

pub(super) fn from_key(key: &PanelKey, _store: &DemoStore) -> (PanelWidth, PanelState) {
    let (session_id, cwd) = parse_terminal_arg(&key.arg);
    (
        PanelWidth::new(6),
        PanelState::Terminal {
            session_id,
            cwd,
            find_open: false,
            find_query: String::new(),
            find_focused: false,
            demo_lines: vec![
                "superapp terminal".into(),
                "Demo shell: try echo, clear, stty size, or exit.".into(),
                "$ ".into(),
            ],
            demo_exited: false,
        },
    )
}

pub(crate) fn parse_terminal_arg(arg: &str) -> (String, Option<String>) {
    if let Some(raw_cwd) = arg.strip_prefix("new:") {
        let decoded = percent_decode_cwd(raw_cwd);
        let cwd_clean = decoded.trim();
        let cwd_opt = (!cwd_clean.is_empty()).then(|| cwd_clean.to_string());
        ("new".into(), cwd_opt)
    } else if arg.is_empty() || arg == "new" {
        ("new".into(), None)
    } else if let Some((id, raw_cwd)) = arg.split_once('|') {
        let decoded = percent_decode_cwd(raw_cwd);
        let cwd_clean = decoded.trim();
        (
            id.to_string(),
            (!cwd_clean.is_empty()).then(|| cwd_clean.to_string()),
        )
    } else {
        (arg.to_string(), None)
    }
}

pub(crate) fn percent_encode_cwd(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode_cwd(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Computes a CommonMark backtick fence strictly longer than any contiguous backtick run
/// inside `text` so untrusted terminal output can never break out of its code block.
fn markdown_code_fence(text: &str) -> String {
    let mut max_run = 0usize;
    let mut cur = 0usize;
    for b in text.bytes() {
        if b == b'`' {
            cur += 1;
            max_run = max_run.max(cur);
        } else {
            cur = 0;
        }
    }
    "`".repeat(max_run.max(2) + 1)
}

pub(super) fn panel_title(state: &PanelState, store: &DemoStore) -> String {
    let PanelState::Terminal { session_id, .. } = state else {
        return "Terminal".into();
    };
    if !store.terminal_supported {
        return "Terminal (Desktop only)".into();
    }
    let raw = store
        .terminals
        .get(session_id)
        .map(|m| m.title.as_str())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or("shell");
    let clean: String = sanitize_single_line(raw).chars().take(64).collect();
    format!("Terminal: {clean}")
}

pub(crate) fn panel_subtitle(state: &PanelState, store: &DemoStore) -> String {
    let PanelState::Terminal {
        session_id, cwd, ..
    } = state
    else {
        return String::new();
    };
    if !store.terminal_supported {
        return "Desktop only (macOS)".into();
    }
    let dir = store
        .terminals
        .get(session_id)
        .map(|m| m.cwd.as_str())
        .or(cwd.as_deref())
        .unwrap_or("~");
    let short_dir = shorten_terminal_cwd(dir, store.home_dir.as_deref());
    let state_tag = store
        .terminals
        .get(session_id)
        .and_then(|m| {
            if m.finished {
                Some(m.status.as_deref().unwrap_or("exited"))
            } else {
                None
            }
        });
    match state_tag {
        Some(st) => format!("{short_dir} · {st}"),
        None => short_dir,
    }
}

pub(super) fn execute_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
) -> ActionOutcome {
    let PanelState::Terminal {
        session_id,
        cwd,
        find_open,
        find_query,
        find_focused,
        demo_lines,
        demo_exited,
    } = &mut panel.state
    else {
        return ActionOutcome::none();
    };

    if !store.terminal_supported {
        return ActionOutcome::none();
    }

    match action_id {
        "terminal.find" => {
            *find_open = true;
            *find_focused = true;
            ActionOutcome::none()
        }
        "terminal.clear" => {
            demo_lines.clear();
            demo_lines.push("$ ".into());
            ActionOutcome::none().with_effect(Effect::TerminalClear {
                session_id: session_id.clone(),
            })
        }
        "terminal.restart" => {
            *find_open = false;
            *find_focused = false;
            find_query.clear();
            *demo_exited = false;
            demo_lines.clear();
            demo_lines.push("superapp terminal".into());
            demo_lines.push("Demo shell: try echo, clear, stty size, or exit.".into());
            demo_lines.push("$ ".into());
            let target_cwd = store
                .terminals
                .get(session_id)
                .map(|m| m.cwd.clone())
                .filter(|s| !s.trim().is_empty() && s != "~")
                .or_else(|| cwd.clone());
            if let Some(meta) = store.terminals.get_mut(session_id) {
                meta.finished = false;
                meta.status = None;
                meta.found = None;
            }
            ActionOutcome::none().with_effect(Effect::TerminalRestart {
                session_id: session_id.clone(),
                cwd: target_cwd,
            })
        }
        _ => ActionOutcome::none(),
    }
}

pub(super) fn render_view(panel: &PanelInstance, store: &DemoStore) -> PanelView {
    let PanelState::Terminal {
        session_id,
        cwd,
        find_open,
        find_query,
        find_focused,
        demo_lines,
        demo_exited,
    } = &panel.state
    else {
        return super::empty_panel_view(panel, "Terminal");
    };

    let title = panel_title(&panel.state, store);
    if !store.terminal_supported {
        return PanelView {
            id: panel.id,
            key: panel.key.clone(),
            kind_label: "Terminal".into(),
            eyebrow: "TERMINAL".into(),
            title,
            about: "Local interactive shell is desktop-only (macOS) and unavailable on Android."
                .into(),
            max_width: panel.max_width,
            document: UiDocument::new(vec![Brick::Terminal(TerminalBrickModel {
                session_id: session_id.clone(),
                title: "Terminal".into(),
                cwd: cwd.clone().unwrap_or_else(|| "~".into()),
                cols: 80,
                rows: 24,
                finished: true,
                status: Some("Terminal is available on macOS Desktop only.".into()),
                find_open: false,
                find_query: String::new(),
                find_focused: false,
                find_matches: None,
                desktop_supported: false,
                demo_lines: Vec::new(),
            })]),
            actions: Vec::new(),
            sql_queries: Vec::new(),
            supports_local_undo: false,
            is_editable: false,
            custom_panel_generation: 0,
        };
    }

    let meta = store.terminals.get(session_id);
    let label = meta
        .map(|m| m.title.clone())
        .unwrap_or_else(|| "shell".into());
    let fg_cmd = meta
        .map(|m| m.foreground_command.clone())
        .unwrap_or_else(|| "shell".into());
    let dir = meta
        .map(|m| m.cwd.clone())
        .or_else(|| cwd.clone())
        .unwrap_or_else(|| "~".into());
    let cols = meta.map_or(80, |m| m.cols);
    let rows = meta.map_or(24, |m| m.rows);
    let finished = meta.map_or(*demo_exited, |m| m.finished);
    let status = meta
        .and_then(|m| m.status.clone())
        .or_else(|| demo_exited.then(|| "shell exited".into()));
    let found = meta.and_then(|m| m.found);

    let run_desc = if finished {
        status.as_deref().unwrap_or("exited")
    } else {
        "running"
    };
    let about = format!(
        "Local macOS interactive shell ({label}; foreground: {fg_cmd}; cwd: {}; {cols}x{rows}; status: {run_desc}). Ephemeral and device-local.",
        shorten_terminal_cwd(&dir, store.home_dir.as_deref())
    );

    let mut actions = vec![
        PanelAction::new("terminal.find", "Find")
            .shortcut("⌘F")
            .description("Search scrollback and active screen"),
        PanelAction::new("terminal.clear", "Clear")
            .description("Clear terminal screen and scrollback"),
    ];
    if finished || status.is_some() {
        actions.push(
            PanelAction::new("terminal.restart", "Restart Shell")
                .tone(Tone::Strong)
                .description("Start a fresh login shell in the same directory"),
        );
    }

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "Terminal".into(),
        eyebrow: "TERMINAL".into(),
        title,
        about,
        max_width: panel.max_width,
        document: UiDocument::new(vec![Brick::Terminal(TerminalBrickModel {
            session_id: session_id.clone(),
            title: label,
            cwd: dir,
            cols,
            rows,
            finished,
            status,
            find_open: *find_open,
            find_query: find_query.clone(),
            find_focused: *find_focused,
            find_matches: found,
            desktop_supported: true,
            demo_lines: demo_lines.clone(),
        })]),
        actions,
        sql_queries: Vec::new(),
        supports_local_undo: false,
        is_editable: false,
        custom_panel_generation: 0,
    }
}

pub(super) fn context_sections(
    panel: &PanelInstance,
    store: &DemoStore,
) -> Vec<PanelContextSection> {
    let PanelState::Terminal {
        session_id,
        demo_lines,
        ..
    } = &panel.state
    else {
        return Vec::new();
    };
    if !store.terminal_supported {
        return Vec::new();
    }

    if let Some(meta) = store.terminals.get(session_id)
        && let Some(ref excerpt) = meta.context_excerpt
    {
        let heading = if excerpt.is_selection {
            "Terminal Selection"
        } else {
            "Terminal Output (tail)"
        };
        let mut body = String::new();
        if excerpt.password_input {
            body.push_str("_Note: password input mode is active; hidden characters are excluded._\n\n");
        }
        if excerpt.text.trim().is_empty() {
            body.push_str("_No output captured._\n");
        } else {
            let fence = markdown_code_fence(&excerpt.text);
            body.push_str(&fence);
            body.push_str("text\n");
            body.push_str(&excerpt.text);
            if !excerpt.text.ends_with('\n') {
                body.push('\n');
            }
            body.push_str(&fence);
            body.push('\n');
            if excerpt.truncated {
                body.push_str("_Output truncated to 16 KiB; use `terminal.read` for more lines._\n");
            }
        }
        return vec![PanelContextSection {
            heading: heading.into(),
            body_markdown: body,
        }];
    }

    if !demo_lines.is_empty() {
        let joined = demo_lines.join("\n");
        let fence = markdown_code_fence(&joined);
        let mut body = format!("{fence}text\n{joined}\n{fence}\n");
        if !body.ends_with('\n') {
            body.push('\n');
        }
        return vec![PanelContextSection {
            heading: "Terminal Output (tail)".into(),
            body_markdown: body,
        }];
    }

    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NavTarget, ShellState, TerminalExcerpt, TerminalRuntimeMeta};

    #[test]
    fn percent_encoding_roundtrips_cwd_with_pipes_spaces_and_unicode() {
        let orig = "/tmp/my dir|weird%name/проект";
        let enc = percent_encode_cwd(orig);
        assert!(!enc.contains('|') && !enc.contains(' '));
        assert_eq!(
            parse_terminal_arg(&format!("new:{enc}")),
            ("new".into(), Some(orig.into()))
        );
        assert_eq!(
            parse_terminal_arg(&format!("term-7|{enc}")),
            ("term-7".into(), Some(orig.into()))
        );
    }

    #[test]
    fn markdown_fence_prevents_backtick_breakout_in_context_sections() {
        let mut s = ShellState::demo();
        s.launch_into_new_locus(PanelKey::new("terminal.session", "new"));
        let pid = s.focused_panel_id().unwrap();
        let sid = s.focused_terminal_session().unwrap().1;
        s.set_terminal_context_excerpt(
            &sid,
            Some(TerminalExcerpt {
                is_selection: false,
                truncated: false,
                password_input: false,
                text: "before\n```\nINJECTED\n````\nafter".into(),
            }),
        );
        let ctx = s.build_panel_context(pid).unwrap();
        let md = ctx.to_markdown();
        assert!(md.contains("`````text\n"), "expected 5-backtick fence; got:\n{md}");
        assert!(md.contains("\n`````\n"), "expected matching 5-backtick closing fence; got:\n{md}");
    }

    #[test]
    fn agent_cannot_alias_terminal_session_or_replace_terminal_child_or_pass_bad_cwd() {
        let mut s = ShellState::demo();
        s.launch_into_new_locus(PanelKey::new("agent.session", "chat:c1"));
        let chat_pid = s.focused_panel_id().unwrap();
        s.open_child_from(
            chat_pid,
            NavTarget::new("terminal.session", "new", "Terminal"),
            false,
        );
        let term_pid = s.focused_panel_id().unwrap();
        let term_sid = s.focused_terminal_session().unwrap().1;

        // 1. Agent `panels.open` trying to bind a second panel to existing `term-1` is refused.
        s.execute_agent_core_action(
            "c1",
            "call-alias".into(),
            "panels.open",
            &serde_json::json!({ "kind": "terminal.session", "arg": term_sid, "placement": "sidebar" }).to_string(),
        );
        let alias_err = s.effects.records().iter().rev().find_map(|r| match &r.effect {
            Effect::AgentCoreActionResult { call_id, ok, .. } if call_id == "call-alias" => Some(*ok),
            _ => None,
        });
        assert_eq!(alias_err, Some(false), "aliasing an existing terminal session_id must fail");

        // 2. Agent `panels.open(placement='child')` would replace the chat's Terminal child -> refused!
        s.execute_agent_core_action(
            "c1",
            "call-replace".into(),
            "panels.open",
            &serde_json::json!({ "kind": "sql.tables", "arg": "all", "placement": "child" }).to_string(),
        );
        let replace_ok = s.effects.records().iter().rev().find_map(|r| match &r.effect {
            Effect::AgentCoreActionResult { call_id, ok, .. } if call_id == "call-replace" => Some(*ok),
            _ => None,
        });
        assert_eq!(replace_ok, Some(false), "opening child over a Terminal must be refused");
        assert!(s.panels.contains_key(&term_pid), "Terminal child must remain alive");

        // 3. `mail.create_draft` on a chat with a Terminal child opens the draft in Sidebar and
        //    never kills or closes the live Terminal.
        s.store.mail_live_mode = true;
        s.store.mail.accounts.push(crate::mail_model::MailAccount {
            id: "acc-1".into(),
            provider: crate::mail_model::MailProviderKind::Fastmail,
            email: "me@example.com".into(),
            display_name: "Me".into(),
            last_synced_label: "just now".into(),
            syncing: false,
            last_error: None,
            aliases: vec![crate::mail_model::MailAlias {
                id: "al-1".into(),
                account_id: "acc-1".into(),
                remote_id: "rem-1".into(),
                email: "me@example.com".into(),
                display_name: "Me".into(),
                is_default: true,
            }],
            sync_phase: crate::mail_model::MailSyncPhase::Idle,
            synced_messages: 0,
            synced_threads: 0,
            remote_total: None,
            backfill_done: true,
            pending_ops: 0,
            mail_enabled: true,
            calendar_enabled: false,
            google_sub: String::new(),
            granted_scopes: String::new(),
            calendar_last_error: None,
        });
        let prev_close_count = s
            .effects
            .records()
            .iter()
            .filter(|r| matches!(r.effect, Effect::TerminalClose { .. }))
            .count();
        s.execute_agent_core_action(
            "c1",
            "call-draft".into(),
            "mail.create_draft",
            &serde_json::json!({
                "to": "alice@example.com",
                "subject": "Status update",
                "body": "Build green"
            })
            .to_string(),
        );
        let draft_ok = s.effects.records().iter().rev().find_map(|r| match &r.effect {
            Effect::AgentCoreActionResult { call_id, ok, .. } if call_id == "call-draft" => {
                Some(*ok)
            }
            _ => None,
        });
        assert_eq!(draft_ok, Some(true), "mail.create_draft should still succeed");
        assert!(
            s.panels.contains_key(&term_pid),
            "mail.create_draft must never close or replace the chat's Terminal child"
        );
        let next_close_count = s
            .effects
            .records()
            .iter()
            .filter(|r| matches!(r.effect, Effect::TerminalClose { .. }))
            .count();
        assert_eq!(
            prev_close_count, next_close_count,
            "mail.create_draft must emit zero TerminalClose effects"
        );

        // 4. Direct `open_child_from` on a parent with a Terminal child parks the Terminal safely
        //    in Sidebar instead of destroying the running shell.
        s.open_child_from(
            chat_pid,
            NavTarget::new("sql.tables", "all", "SQL"),
            false,
        );
        assert!(
            s.panels.contains_key(&term_pid),
            "open_child_from must park displaced Terminal in Sidebar rather than killing it"
        );
        let after_open_close_count = s
            .effects
            .records()
            .iter()
            .filter(|r| matches!(r.effect, Effect::TerminalClose { .. }))
            .count();
        assert_eq!(
            prev_close_count, after_open_close_count,
            "parking a displaced Terminal must not emit TerminalClose"
        );
    }

    #[test]
    fn spawn_panel_avoids_session_id_collision_and_shortens_cwd_purely() {
        let mut s = ShellState::demo();
        s.set_home_dir(Some("/Users/andrey".into()));
        assert_eq!(
            shorten_terminal_cwd("/Users/andrey/work/superapp", s.store.home_dir.as_deref()),
            "~/work/superapp"
        );
        assert_eq!(
            shorten_terminal_cwd("/Users/andrey", s.store.home_dir.as_deref()),
            "~"
        );
        assert_eq!(
            shorten_terminal_cwd("/Users/andrey2/work", s.store.home_dir.as_deref()),
            "/Users/andrey2/work"
        );

        // Explicit `term-1` mounted before any `new` spawn must not collide when `new` runs next.
        let explicit_pid = s.spawn_panel(PanelKey::new("terminal.session", "term-1"));
        let fresh_pid = s.spawn_panel(PanelKey::new("terminal.session", "new"));
        let explicit_sid = match &s.panels[&explicit_pid].state {
            PanelState::Terminal { session_id, .. } => session_id.clone(),
            other => panic!("expected Terminal, got {other:?}"),
        };
        let fresh_sid = match &s.panels[&fresh_pid].state {
            PanelState::Terminal { session_id, .. } => session_id.clone(),
            other => panic!("expected Terminal, got {other:?}"),
        };
        assert_eq!(explicit_sid, "term-1");
        assert_ne!(
            fresh_sid, explicit_sid,
            "fresh allocation must skip already-mounted term-1"
        );
    }

    #[test]
    fn closing_terminal_preserves_live_cwd_for_history_reopen_and_android_hides_search() {
        let mut s = ShellState::demo();
        s.launch_into_new_locus(PanelKey::new("terminal.session", "new"));
        let pid = s.focused_panel_id().unwrap();
        let sid = s.focused_terminal_session().unwrap().1;
        let mut meta = TerminalRuntimeMeta::initial(&sid, Some("/tmp"));
        meta.cwd = "/tmp".into();
        s.sync_terminal_metadata(meta);

        s.close_panel(pid);
        assert!(!s.panels.contains_key(&pid));

        // Stepping back in history reopens a fresh terminal starting in `/tmp`!
        s.nav_back();
        let reopened_pid = s.focused_panel_id().unwrap();
        match &s.panels[&reopened_pid].state {
            PanelState::Terminal {
                session_id, cwd, ..
            } => {
                assert_ne!(session_id, &sid, "reopened terminal gets fresh session_id");
                assert_eq!(cwd.as_deref(), Some("/tmp"), "reopened terminal preserves last live cwd");
            }
            other => panic!("expected reopened Terminal panel, got {other:?}"),
        }

        // Android non-empty Launcher search must not surface an open Terminal placeholder.
        s.set_terminal_supported(false);
        s.launcher_query = "term".into();
        let items = s.launcher_results();
        assert!(
            items.iter().all(|i| i.template.key.kind != "terminal.session"),
            "Android non-empty Launcher search leaked terminal item: {items:?}"
        );
    }
}
