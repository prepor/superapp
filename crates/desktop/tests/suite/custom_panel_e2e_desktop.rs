//! Layer 3 GPUI `VisualTestContext` E2E tests for Agent-Authored Custom Panels:
//! - Real `SuperappShell` + real `CustomPanelEngine` (QuickJS-NG) + real `AgentEngine` (Mock SSE)
//! - Agent calls `custom_panels.create` -> panel auto-opens beside chat, mounts in QuickJS, renders
//!   BOTH Tier-1 `ListView` (with `@tag` filter) AND Tier-2 monochrome primitives (`Metric`,
//!   `BarChart`, `Sparkline`, `Progress`, `Tabs`, `Toggle`, `Button`, `Input`) inside real GPUI
//! - Interactive `Button` callback executes in QuickJS and live-updates the rendered GPUI tree
//! - Agent calls `custom_panels.update` -> atomic hot-reload repaints in place to v2
//! - `⌘K` Launcher discovers the custom panel, `⌘I` Context Inspector displays JS `context()` + SQL,
//!   and `⇧⌘A` attaches the custom panel as a live context pill into a new chat!

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use gpui::{TestAppContext, px, size};
use superapp_agents::{
    AgentCredentialStore, AgentEngine, AgentEngineConfig, MemoryAgentCredentialStore,
};
use superapp_core::{
    AgentRunStatus, Brick, CustomNodeKind, OverlayMode, PanelKey, ShellState,
};
use superapp_custom_panels::{CustomPanelConfig, CustomPanelEngine};
use superapp_desktop::{
    AgentRuntimeMode, CustomPanelRuntimeMode, MailRuntimeMode, ShellDeps, SuperappShell,
};

fn start_mock_anthropic_server(sse_turns: Vec<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock anthropic");
    let addr = listener.local_addr().unwrap();
    let idx = Arc::new(AtomicUsize::new(0));
    let turns = Arc::new(sse_turns);

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 32768];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            if let Some((hdr, body_part)) = raw.split_once("\r\n\r\n") {
                let cl: usize = hdr
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut have = body_part.len();
                while have < cl {
                    let mut more = [0u8; 8192];
                    match stream.read(&mut more) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => have += k,
                    }
                }
            }
            let i = idx.fetch_add(1, Ordering::SeqCst);
            let body = turns
                .get(i)
                .cloned()
                .unwrap_or_else(|| turns.last().cloned().unwrap_or_default());
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    format!("http://{}", addr)
}

fn sse_tool_turn(id: &str, name: &str, input_json: &str) -> String {
    let escaped = serde_json::to_string(input_json).unwrap();
    [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m_tool\",\"usage\":{\"input_tokens\":100}}}\n\n".to_string(),
        format!("event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\",\"input\":{{}}}}}}\n\n"),
        format!("event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{escaped}}}}}\n\n"),
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n".to_string(),
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":40}}\n\n".to_string(),
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_string(),
    ]
    .concat()
}

fn sse_text_turn(text: &str) -> String {
    let escaped = serde_json::to_string(text).unwrap();
    [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m_end\",\"usage\":{\"input_tokens\":90}}}\n\n".to_string(),
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n".to_string(),
        format!("event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":{escaped}}}}}\n\n"),
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n".to_string(),
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":20}}\n\n".to_string(),
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_string(),
    ]
    .concat()
}

fn find_button_callback(bricks: &[Brick], label: &str) -> Option<u64> {
    fn walk(node: &superapp_core::CustomUiNode, label: &str) -> Option<u64> {
        if let CustomNodeKind::Button {
            label: l, on_click, ..
        } = &node.kind
            && l == label
        {
            return Some(*on_click);
        }
        for c in &node.children {
            if let Some(id) = walk(c, label) {
                return Some(id);
            }
        }
        None
    }
    for b in bricks {
        if let Brick::Custom(n) = b
            && let Some(id) = walk(n, label)
        {
            return Some(id);
        }
    }
    None
}

fn bricks_contain_metric_value(bricks: &[Brick], expected: &str) -> bool {
    fn walk(node: &superapp_core::CustomUiNode, expected: &str) -> bool {
        if let CustomNodeKind::Metric { value, .. } = &node.kind
            && value == expected
        {
            return true;
        }
        node.children.iter().any(|c| walk(c, expected))
    }
    bricks.iter().any(|b| match b {
        Brick::Custom(n) => walk(n, expected),
        _ => false,
    })
}

#[gpui::test]
fn desktop_agent_creates_custom_panel_renders_interactive_bricks_and_hot_reloads(
    cx: &mut TestAppContext,
) {
    let v1_code = r#"
import { View, header, listView, col, row, metric, badge, progress, barChart, sparkline, tabs, toggle, button, input } from "superapp/ui";
export default class OpsBoard extends View {
  init() {
    this.clicks = 0;
    this.tab = "all";
    this.live = true;
    this.note = "";
  }
  title() { return "Ops Board v1"; }
  context() {
    return {
      about: "Ops Board live clicks=" + this.clicks,
      sqlQueries: [{ name: "Custom panels", sql: "SELECT slug, version FROM custom_panels" }],
    };
  }
  render(cx) {
    return [
      header("Ops Board v1", { stats: [{ label: "clicks", value: String(this.clicks), tone: "strong" }] }),
      col([
        row([
          metric({ label: "Counter", value: String(this.clicks), tone: "signal" }),
          badge(this.live ? "LIVE" : "PAUSED", { tone: this.live ? "signal" : "neutral" }),
        ], { gap: 8 }),
        progress({ value: Math.min(100, this.clicks * 25 + 25), max: 100, label: "Quota" }),
        barChart({ items: [{ label: "Alpha", value: 42, tone: "strong" }, { label: "Beta", value: 18 }] }),
        sparkline({ values: [4, 7, 5, 11, 9, 14], label: "Velocity" }),
        tabs({
          items: [{ id: "all", label: "All" }, { id: "vip", label: "VIP" }],
          activeId: this.tab,
          onSelect: (cx, ev) => { this.tab = ev.id; cx.notify(); },
        }),
        toggle({
          label: "Auto refresh",
          checked: this.live,
          onChange: (cx, ev) => { this.live = ev.checked; cx.notify(); },
        }),
        input({
          id: "note",
          value: this.note,
          placeholder: "Quick note…",
          onChange: (cx, ev) => { this.note = ev.value; cx.notify(); },
        }),
        button("Bump Counter", {
          tone: "strong",
          onClick: (cx) => { this.clicks += 1; cx.notify(); },
        }),
      ], { gap: 8 }),
      listView({
        id: "ops-items",
        placeholder: "Filter items · @vip",
        tags: [{ name: "vip", kind: "boolean", description: "VIP entries" }],
        rows: [
          { key: "r1", title: "Deploy API", subtitle: "us-east", tags: ["vip"] },
          { key: "r2", title: "Rotate logs", subtitle: "eu-west", tags: [] },
        ],
      }),
    ];
  }
}
"#;

    let v2_code = r#"
import { View, header, metric } from "superapp/ui";
export default class OpsBoard extends View {
  title() { return "Ops Board v2"; }
  render() {
    return [
      header("Ops Board v2"),
      metric({ label: "Version", value: "v2-live", tone: "strong" }),
    ];
  }
}
"#;

    let create_input = serde_json::json!({
        "slug": "ops-board",
        "title": "Ops Board",
        "subtitle": "Live operations board",
        "capabilities": ["sql_read", "kv", "actions"],
        "code_js": v1_code,
        "note": "Initial v1"
    })
    .to_string();

    let update_input = serde_json::json!({
        "slug": "ops-board",
        "code_js": v2_code,
        "note": "Hot reload v2"
    })
    .to_string();

    // First chat run creates v1 and finishes; second chat run hot-reloads to v2.
    let base_url = start_mock_anthropic_server(vec![
        sse_tool_turn("tu_create", "custom_panels__create", &create_input),
        sse_text_turn("Created custom.ops-board v1."),
        sse_tool_turn("tu_update", "custom_panels__update", &update_input),
        sse_text_turn("Updated custom.ops-board to v2."),
    ]);

    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");

    let creds = Arc::new(MemoryAgentCredentialStore::default());
    creds.set_api_key("sk-ant-test-custom").expect("set key");
    let (ag_wake_tx, ag_wake_rx) = smol::channel::bounded::<()>(1);
    let agent_engine = Arc::new(
        AgentEngine::start(
            AgentEngineConfig::for_test(data_dir.clone(), cache_dir, base_url),
            creds,
            None,
            move || {
                let _ = ag_wake_tx.try_send(());
            },
        )
        .expect("start AgentEngine"),
    );

    let (cp_wake_tx, cp_wake_rx) = smol::channel::bounded::<()>(1);
    let cp_engine = Arc::new(
        CustomPanelEngine::start(CustomPanelConfig::for_test(data_dir, true), move || {
            let _ = cp_wake_tx.try_send(());
        })
        .expect("start CustomPanelEngine"),
    );

    let deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_agent_mode(AgentRuntimeMode::Injected {
            engine: Arc::clone(&agent_engine),
            wake_rx: Some(ag_wake_rx),
        })
        .with_custom_panel_mode(CustomPanelRuntimeMode::Injected {
            engine: Arc::clone(&cp_engine),
            wake_rx: Some(cp_wake_rx),
        });

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    vcx.simulate_frame();

    // Open a new Agent chat and send message asking to create `custom.ops-board`
    let chat_pid = shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("agent.session", "new"));
        let chat_pid = s.state().focused_panel_id().unwrap();
        assert!(
            s.state_mut()
                .edit_panel_text(chat_pid, "Create ops-board panel".into())
        );
        assert!(s.state_mut().send_agent_composer(chat_pid));
        s.notify_state_changed_now(cx);
        chat_pid
    });
    vcx.simulate_frame();

    // Pump both engines until `custom.ops-board` auto-opens, renders v1 snapshot, AND first agent run completes!
    let deadline = Instant::now() + Duration::from_secs(12);
    let ops_pid = loop {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
            s.poll_custom_panel_runtime_now(cx);
        });
        vcx.simulate_frame();

        let ready = shell.read_with(vcx, |s, _| {
            let chat_done = s
                .state()
                .store
                .agents
                .chat_details
                .iter()
                .any(|d| d.active_status == AgentRunStatus::Done);
            let pid = s.state().panels.iter().find_map(|(&pid, p)| {
                if p.key.kind == "custom.ops-board"
                    && s.state()
                        .panel_view(pid)
                        .is_some_and(|v| bricks_contain_metric_value(&v.document.bricks, "0"))
                {
                    Some(pid)
                } else {
                    None
                }
            });
            if chat_done { pid } else { None }
        });
        if let Some(pid) = ready {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for custom.ops-board v1 to open & render"
        );
        std::thread::sleep(Duration::from_millis(20));
    };

    // Verify Tier-1 ListView + Tier-2 Button are both present in rendered view, then fire Button click!
    let (bump_gen, bump_cb) = shell.read_with(vcx, |s, _| {
        let v = s.state().panel_view(ops_pid).unwrap();
        assert!(
            v.document
                .bricks
                .iter()
                .any(|b| matches!(b, Brick::ListView(_))),
            "Tier-1 ListView brick must render alongside Tier-2 custom bricks"
        );
        (
            v.custom_panel_generation,
            find_button_callback(&v.document.bricks, "Bump Counter")
                .expect("Bump Counter button callback"),
        )
    });
    assert!(bump_gen >= 1, "rendered custom panel view must carry live generation");

    shell.update(vcx, |s, cx| {
        s.state_mut().focus_panel(ops_pid);
        assert!(
            s.state_mut()
                .dispatch_custom_panel_event(ops_pid, bump_gen, bump_cb, "{}".into())
        );
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    // Wait for QuickJS callback to re-render counter = "1"
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        shell.update(vcx, |s, cx| {
            s.poll_custom_panel_runtime_now(cx);
        });
        vcx.simulate_frame();
        let bumped = shell.read_with(vcx, |s, _| {
            s.state()
                .panel_view(ops_pid)
                .is_some_and(|v| bricks_contain_metric_value(&v.document.bricks, "1"))
        });
        if bumped {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Button callback to update counter to 1"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Verify Context Inspector (`⇧⌘I`) exposes the JS `context()` summary & SQL query!
    vcx.simulate_keystrokes("cmd-shift-i");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.state().overlay, OverlayMode::ContextInspector);
        let ctx = s.state().focused_context().unwrap();
        let md = ctx.to_markdown();
        assert!(
            md.contains("Ops Board live clicks=1"),
            "Context Inspector must include JS context(): {md}"
        );
        assert!(
            ctx.sql_queries.iter().any(|q| q.sql.contains("custom_panels")),
            "Context Inspector must include JS sqlQueries: {:?}",
            ctx.sql_queries
        );
    });
    vcx.simulate_keystrokes("escape");
    vcx.simulate_frame();

    // Verify `⌘K` Launcher discovers `"Ops Board"`!
    vcx.simulate_keystrokes("cmd-k");
    vcx.simulate_frame();
    shell.update(vcx, |s, cx| {
        s.state_mut().launcher_query = "ops board".into();
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        let items = s.state().launcher_results();
        assert!(
            items.iter().any(|i| i.template.key.kind == "custom.ops-board"),
            "⌘K Launcher must surface custom.ops-board"
        );
    });
    vcx.simulate_keystrokes("escape");
    vcx.simulate_frame();

    // Now send second agent turn on the exact same live chat panel -> `custom_panels.update` hot-reloads to v2!
    shell.update(vcx, |s, cx| {
        s.state_mut().focus_panel(chat_pid);
        assert!(
            s.state_mut()
                .edit_panel_text(chat_pid, "Upgrade ops-board to v2".into())
        );
        assert!(s.state_mut().send_agent_composer(chat_pid));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
            s.poll_custom_panel_runtime_now(cx);
        });
        vcx.simulate_frame();
        let v2_live = shell.read_with(vcx, |s, _| {
            let chat_done = s.state().store.agents.chat_details.iter().any(|d| {
                d.active_status == AgentRunStatus::Done
                    && d.turns
                        .iter()
                        .any(|t| t.text.contains("Updated custom.ops-board to v2"))
            });
            let panel_v2 = s
                .state()
                .panel_view(ops_pid)
                .is_some_and(|v| bricks_contain_metric_value(&v.document.bricks, "v2-live"));
            chat_done && panel_v2
        });
        if v2_live {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for atomic hot-reload to v2-live"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Finally verify `custom.panels` & `custom.panel_detail` render cleanly inside GPUI!
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("custom.panels", "all"));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("custom.panel_detail", "ops-board"));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    cp_engine.shutdown();
}

#[gpui::test]
fn transient_custom_panel_dashboard_layout_and_reply_panel_link_work_e2e(
    cx: &mut gpui::TestAppContext,
) {
    // Reproduces the exact Inbox Dashboard layout structure (4 KPI metrics in a row, 2 side-by-side
    // cards with long email + counter in a space-between row, and 2 bottom metrics) as a transient
    // panel, verifies zero DB persistence, and verifies clickable panel links from agent chat!
    let dash_code = r#"
import { View, header, col, row, card, metric, progress, barChart, sparkline, text, tabs } from "superapp/ui";
export default class InboxDashboard extends View {
  init() { this.tab = "overview"; }
  render() {
    return [
      header("Inbox Dashboard", {
        stats: [
          { label: "threads", value: "565", tone: "strong" },
          { label: "unread", value: "470", tone: "signal" },
          { label: "accounts", value: "2" },
        ],
      }),
      tabs({
        items: [{ id: "overview", label: "Overview" }, { id: "senders", label: "Senders" }],
        activeId: this.tab,
        onSelect: (cx, ev) => { this.tab = ev.id; cx.notify(); },
      }),
      row([
        metric({ label: "Threads", value: "565", detail: "177 senders" }),
        metric({ label: "Unread", value: "470", detail: "83% of inbox", tone: "signal" }),
        metric({ label: "Last 7 days", value: "284", detail: "40.6/day" }),
        metric({ label: "Older than 30d", value: "13", detail: "2% stale", tone: "alert" }),
      ], { gap: 8 }),
      progress({ value: 95, max: 565, label: "Read 95 / 565" }),
      card([
        text("Arrivals · last 30 days", { weight: "semibold", size: "sm" }),
        sparkline({ values: [2, 3, 4, 10, 46, 118, 22, 18], label: "peak 118/day · today 46", tone: "signal" }),
      ]),
      row([
        card([
          text("Age of threads", { weight: "semibold", size: "sm" }),
          barChart({ items: [{ label: "< 24h", value: 46, detail: "46 · 28 unread" }, { label: "1-7 days", value: 238, detail: "238 · 196 unread" }] }),
        ]),
        card([
          text("Accounts", { weight: "semibold", size: "sm" }),
          row([text("andrey.rudenko@stelaxis.com", { weight: "medium", size: "sm", truncate: true }), text("47 / 57", { mono: true, size: "sm" })], { justify: "between", gap: 8 }),
          progress({ value: 82, max: 100, label: "82% unread", tone: "signal" }),
        ]),
      ], { gap: 10 }),
      row([
        metric({ label: "With attachments", value: "22" }),
        metric({ label: "With drafts", value: "3" }),
      ], { gap: 8 }),
    ];
  }
}
"#;

    let open_transient_input = serde_json::json!({
        "slug": "inbox-dash",
        "title": "Inbox Dashboard",
        "default_width": 8,
        "capabilities": ["sql_read", "actions"],
        "code_js": dash_code,
    })
    .to_string();

    let base_url = start_mock_anthropic_server(vec![
        sse_tool_turn(
            "tu_trans",
            "custom_panels__open_transient",
            &open_transient_input,
        ),
        sse_text_turn(
            "Opened [Inbox Dashboard](superapp://panel/custom.transient.inbox-dash) and see [Inbox](superapp://panel/mail.inbox).",
        ),
    ]);

    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");

    let creds = Arc::new(MemoryAgentCredentialStore::default());
    creds.set_api_key("sk-ant-test-transient").expect("set key");
    let (ag_wake_tx, ag_wake_rx) = smol::channel::bounded::<()>(1);
    let agent_engine = Arc::new(
        AgentEngine::start(
            AgentEngineConfig::for_test(data_dir.clone(), cache_dir, base_url),
            creds,
            None,
            move || {
                let _ = ag_wake_tx.try_send(());
            },
        )
        .expect("start AgentEngine"),
    );

    let (cp_wake_tx, cp_wake_rx) = smol::channel::bounded::<()>(1);
    let cp_engine = Arc::new(
        CustomPanelEngine::start(CustomPanelConfig::for_test(data_dir, false), move || {
            let _ = cp_wake_tx.try_send(());
        })
        .expect("start CustomPanelEngine"),
    );

    let deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_agent_mode(AgentRuntimeMode::Injected {
            engine: Arc::clone(&agent_engine),
            wake_rx: Some(ag_wake_rx),
        })
        .with_custom_panel_mode(CustomPanelRuntimeMode::Injected {
            engine: Arc::clone(&cp_engine),
            wake_rx: Some(cp_wake_rx),
        });

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1280.0), px(820.0)));
    vcx.simulate_frame();

    let chat_pid = shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("agent.session", "new"));
        let pid = s.state().focused_panel_id().unwrap();
        assert!(s.state_mut().edit_panel_text(pid, "Show transient dashboard".into()));
        assert!(s.state_mut().send_agent_composer(pid));
        s.notify_state_changed_now(cx);
        pid
    });
    vcx.simulate_frame();

    let deadline = Instant::now() + Duration::from_secs(12);
    let transient_pid = loop {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
            s.poll_custom_panel_runtime_now(cx);
        });
        vcx.simulate_frame();
        let found = shell.read_with(vcx, |s, _| {
            let pid = s
                .state()
                .panels
                .iter()
                .find_map(|(&id, p)| (p.key.kind == "custom.transient.inbox-dash").then_some(id))?;
            let ready = s
                .state()
                .panel_view(pid)
                .is_some_and(|v| bricks_contain_metric_value(&v.document.bricks, "565"));
            let chat_done = s.state().store.agents.chat_details.iter().any(|d| {
                d.active_status == AgentRunStatus::Done
                    && d.turns.iter().any(|t| t.text.contains("superapp://panel/"))
            });
            (ready && chat_done).then_some(pid)
        });
        if let Some(pid) = found {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for transient dashboard render"
        );
        std::thread::sleep(Duration::from_millis(20));
    };

    // Resize to compact width too to exercise narrow 4u clipping/wrapping without panic!
    vcx.simulate_resize(size(px(720.0), px(720.0)));
    vcx.simulate_frame();

    // Verify zero persistence in SQLite `custom_panels`!
    let cp_db = superapp_custom_panels::CustomPanelsDb::open(cp_engine.db_path()).unwrap();
    assert!(
        cp_db.list_summaries().unwrap().is_empty(),
        "transient panel must NOT be saved in superapp.db"
    );

    // Click panel link in agent reply -> focuses existing transient panel without duplicating!
    shell.update(vcx, |s, cx| {
        let count_before = s.state().panels.len();
        assert!(s.state_mut().open_link_from_panel(
            Some(chat_pid),
            "superapp://panel/custom.transient.inbox-dash".into()
        ));
        assert_eq!(s.state().focused_panel_id(), Some(transient_pid));
        assert_eq!(s.state().panels.len(), count_before);
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    cp_engine.shutdown();
}

#[gpui::test]
fn custom_panel_detail_run_panel_works_via_footer_click_and_enter(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, point};
    use superapp_desktop::DesktopTestProbe;

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    // Seed one persistent custom panel in superapp.db.
    let db = superapp_custom_panels::CustomPanelsDb::open(&data_dir.join("superapp.db")).unwrap();
    db.create_panel(superapp_custom_panels::CreateCustomPanelInput {
        slug: "demo-dash".into(),
        title: "Demo Dash".into(),
        subtitle: "Demo subtitle".into(),
        description: "Demo description".into(),
        kind_label: "Custom".into(),
        default_width: 6,
        launcher_visible: true,
        capabilities: vec![],
        code_js: r#"
import { View, header, metric } from "superapp/ui";
export default class DemoDash extends View {
  render() {
    return [
      header("Demo Dash"),
      metric({ label: "Status", value: "LIVE-OK" }),
    ];
  }
}
"#
        .into(),
        note: "v1".into(),
    })
    .expect("seed custom panel");
    drop(db);

    let (cp_wake_tx, cp_wake_rx) = smol::channel::bounded::<()>(1);
    let cp_engine = Arc::new(
        CustomPanelEngine::start(CustomPanelConfig::for_test(data_dir, false), move || {
            let _ = cp_wake_tx.try_send(());
        })
        .expect("start CustomPanelEngine"),
    );

    let probe = DesktopTestProbe::new();
    cx.set_global(probe.clone());

    let deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_custom_panel_mode(CustomPanelRuntimeMode::Injected {
            engine: Arc::clone(&cp_engine),
            wake_rx: Some(cp_wake_rx),
        });

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1280.0), px(820.0)));
    vcx.simulate_frame();

    // Wait for initial custom_panels hydration.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        shell.update(vcx, |s, cx| s.poll_custom_panel_runtime_now(cx));
        vcx.simulate_frame();
        let hydrated = shell.read_with(vcx, |s, _| {
            s.state()
                .store
                .custom_panels
                .panels
                .iter()
                .any(|p| p.slug == "demo-dash")
        });
        if hydrated {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for hydration");
        std::thread::sleep(Duration::from_millis(15));
    }

    // 1. Open `custom.panel_detail` and click the `[⏎] Run Panel` footer chip directly via mouse.
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("custom.panel_detail", "demo-dash"));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    let footer = probe
        .snapshot()
        .footer_bounds
        .expect("footer bounds must be recorded");
    let run_panel_pt = point(footer.origin.x + px(48.0), footer.origin.y + px(20.0));
    vcx.simulate_click(run_panel_pt, Modifiers::none());
    vcx.simulate_frame();

    let focused_after_click = shell.read_with(vcx, |s, _| {
        s.state()
            .focused_panel_id()
            .and_then(|id| s.state().panels.get(&id))
            .map(|p| (p.id, p.key.clone()))
    });
    let (live_pid_1, live_key_1) = focused_after_click.expect("panel must be focused after click");
    assert_eq!(
        live_key_1,
        PanelKey::new("custom.demo-dash", ""),
        "clicking Run Panel in footer must open & focus custom.demo-dash"
    );

    // Wait for QuickJS mount & live render of `"LIVE-OK"` on the opened panel.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        shell.update(vcx, |s, cx| s.poll_custom_panel_runtime_now(cx));
        vcx.simulate_frame();
        let rendered = shell.read_with(vcx, |s, _| {
            s.state()
                .panel_view(live_pid_1)
                .is_some_and(|v| bricks_contain_metric_value(&v.document.bricks, "LIVE-OK"))
        });
        if rendered {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for LIVE-OK render");
        std::thread::sleep(Duration::from_millis(15));
    }

    // 2. Open a fresh `custom.panel_detail` locus and press Enter (`⏎`).
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("custom.panel_detail", "demo-dash"));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    vcx.simulate_keystrokes("enter");
    vcx.simulate_frame();

    let (live_pid_2, live_key_2) = shell
        .read_with(vcx, |s, _| {
            s.state()
                .focused_panel_id()
                .and_then(|id| s.state().panels.get(&id))
                .map(|p| (p.id, p.key.clone()))
        })
        .expect("panel must be focused after Enter");
    assert_eq!(
        live_key_2,
        PanelKey::new("custom.demo-dash", ""),
        "pressing Enter on custom.panel_detail must open & focus custom.demo-dash"
    );

    // 3. From live `custom.demo-dash`, open `Code` (`custom.panel_detail`) then press Enter (`Run Panel`):
    //    must cleanly focus back to the live parent `live_pid_2` without spawning a duplicate VM.
    shell.update(vcx, |s, cx| {
        s.state_mut().run_panel_action(live_pid_2, "custom_panel.inspect");
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    let count_before_back = shell.read_with(vcx, |s, _| s.state().panels.len());
    vcx.simulate_keystrokes("enter");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.state().focused_panel_id(),
            Some(live_pid_2),
            "Run Panel from Code inspector opened off a live panel must focus the live parent"
        );
        assert_eq!(
            s.state().panels.len(),
            count_before_back,
            "Run Panel must not spawn a duplicate live panel next to its parent"
        );
    });

    // 4. Open `custom.panels` list and press `o` (`Run`): opens & focuses `custom.demo-dash`.
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("custom.panels", "all"));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    vcx.simulate_keystrokes("o");
    vcx.simulate_frame();
    let focused_after_o = shell.read_with(vcx, |s, _| {
        s.state()
            .focused_panel_id()
            .and_then(|id| s.state().panels.get(&id))
            .map(|p| p.key.clone())
    });
    assert_eq!(
        focused_after_o,
        Some(PanelKey::new("custom.demo-dash", "")),
        "pressing `o` (Run) in custom.panels must open & focus the highlighted custom panel"
    );

    cp_engine.shutdown();
}

#[gpui::test]
fn inbox_dashboard_accounts_row_never_squishes_counter_or_overlaps_next_row(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{Bounds, Pixels, div, prelude::*};
    use std::cell::RefCell;
    use std::rc::Rc;
    use superapp_core::{
        CustomBarItem, CustomFontSize, CustomFontWeight, CustomInk, CustomJustify, CustomNodeKind,
        CustomStyle, CustomUiNode, PanelId, Tone,
    };
    use superapp_desktop::render_custom::render_custom_node;
    use superapp_desktop::test_probe::probe_layout;
    use superapp_desktop::theme::Theme;

    let node = |kind: CustomNodeKind, style: CustomStyle, children: Vec<CustomUiNode>| CustomUiNode {
        id: None,
        kind,
        style,
        children,
    };
    let make_account = |email: &str, count: &str, pct_permille: u16, pct_label: &str| {
        node(
            CustomNodeKind::Column,
            CustomStyle {
                gap_px: 4,
                ..Default::default()
            },
            vec![
                node(
                    CustomNodeKind::Row,
                    CustomStyle {
                        justify: CustomJustify::SpaceBetween,
                        gap_px: 8,
                        ..Default::default()
                    },
                    vec![
                        node(
                            CustomNodeKind::Text {
                                text: email.into(),
                                selectable: true,
                            },
                            CustomStyle {
                                font_size: CustomFontSize::Sm,
                                truncate: true,
                                flex_weight: Some(1),
                                ..Default::default()
                            },
                            vec![],
                        ),
                        node(
                            CustomNodeKind::Text {
                                text: count.into(),
                                selectable: true,
                            },
                            CustomStyle {
                                font_size: CustomFontSize::Sm,
                                mono: true,
                                ink: CustomInk::Secondary,
                                ..Default::default()
                            },
                            vec![],
                        ),
                    ],
                ),
                node(
                    CustomNodeKind::Progress {
                        value_permille: pct_permille,
                        label: Some(pct_label.into()),
                        tone: Tone::Signal,
                    },
                    CustomStyle::default(),
                    vec![],
                ),
                node(
                    CustomNodeKind::Text {
                        text: "synced 1m ago".into(),
                        selectable: true,
                    },
                    CustomStyle {
                        font_size: CustomFontSize::Xs,
                        ink: CustomInk::Muted,
                        ..Default::default()
                    },
                    vec![],
                ),
            ],
        )
    };

    let cards_row = node(
        CustomNodeKind::Row,
        CustomStyle {
            gap_px: 8,
            ..Default::default()
        },
        vec![
            node(
                CustomNodeKind::Card { on_click: None },
                CustomStyle {
                    border: true,
                    radius_px: 4,
                    pad_x_px: 12,
                    pad_y_px: 12,
                    gap_px: 6,
                    flex_weight: Some(1),
                    ..Default::default()
                },
                vec![
                    node(
                        CustomNodeKind::Text {
                            text: "Age of threads".into(),
                            selectable: true,
                        },
                        CustomStyle {
                            font_size: CustomFontSize::Sm,
                            font_weight: CustomFontWeight::Semibold,
                            ..Default::default()
                        },
                        vec![],
                    ),
                    node(
                        CustomNodeKind::BarChart {
                            items: vec![
                                CustomBarItem { label: "< 24h".into(), value: 46, detail: Some("46 · 28 unread".into()), tone: Tone::Strong },
                                CustomBarItem { label: "1–7 days".into(), value: 238, detail: Some("238 · 196 unread".into()), tone: Tone::Strong },
                                CustomBarItem { label: "8–30 days".into(), value: 268, detail: Some("268 · 246 unread".into()), tone: Tone::Strong },
                                CustomBarItem { label: "31–90 days".into(), value: 9, detail: Some("9 · 0 unread".into()), tone: Tone::Alert },
                                CustomBarItem { label: "> 90 days".into(), value: 4, detail: Some("4 · 0 unread".into()), tone: Tone::Alert },
                            ],
                            max_value: None,
                        },
                        CustomStyle::default(),
                        vec![],
                    ),
                ],
            ),
            node(
                CustomNodeKind::Card { on_click: None },
                CustomStyle {
                    border: true,
                    radius_px: 4,
                    pad_x_px: 12,
                    pad_y_px: 12,
                    gap_px: 8,
                    flex_weight: Some(1),
                    ..Default::default()
                },
                vec![
                    node(
                        CustomNodeKind::Text {
                            text: "Accounts".into(),
                            selectable: true,
                        },
                        CustomStyle {
                            font_size: CustomFontSize::Sm,
                            font_weight: CustomFontWeight::Semibold,
                            ..Default::default()
                        },
                        vec![],
                    ),
                    make_account("ceo@prepor.ru", "423 / 508", 833, "83% unread"),
                    make_account("andrey.rudenko@stelaxis.com", "47 / 57", 825, "82% unread"),
                ],
            ),
        ],
    );

    let bottom_row = node(
        CustomNodeKind::Row,
        CustomStyle {
            gap_px: 8,
            ..Default::default()
        },
        vec![
            node(
                CustomNodeKind::Metric {
                    label: "With attachments".into(),
                    value: "22".into(),
                    detail: None,
                    tone: Tone::Neutral,
                },
                CustomStyle {
                    flex_weight: Some(1),
                    ..Default::default()
                },
                vec![],
            ),
            node(
                CustomNodeKind::Metric {
                    label: "With drafts".into(),
                    value: "3".into(),
                    detail: None,
                    tone: Tone::Neutral,
                },
                CustomStyle {
                    flex_weight: Some(1),
                    ..Default::default()
                },
                vec![],
            ),
        ],
    );

    type MeasuredBounds = Rc<RefCell<Vec<(&'static str, Bounds<Pixels>)>>>;
    let measured: MeasuredBounds = Rc::new(RefCell::new(Vec::new()));
    struct ProbeView {
        cards_row: CustomUiNode,
        bottom_row: CustomUiNode,
        measured: MeasuredBounds,
    }
    impl gpui::Render for ProbeView {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let theme = Theme::monochrome();
            let sel = Rc::new(RefCell::new(Default::default()));
            let cur = Rc::new(RefCell::new(Default::default()));
            let m1 = self.measured.clone();
            let m2 = self.measured.clone();
            let m3 = self.measured.clone();
            let m4 = self.measured.clone();
            let m5 = self.measured.clone();
            let m6 = self.measured.clone();
            self.measured.borrow_mut().clear();

            // Render exact InboxDashboard structure inside a constrained `overflow_y_scroll()`
            // container (matching `workspace.rs`), plus standalone wide & narrow probes.
            let root_col = CustomUiNode {
                id: None,
                kind: CustomNodeKind::Column,
                style: CustomStyle {
                    gap_px: 12,
                    ..Default::default()
                },
                children: vec![self.cards_row.clone(), self.bottom_row.clone()],
            };
            let root_el = render_custom_node(
                PanelId(1), 1, "root", &root_col, None, true, false, &theme, &sel, &cur, |_, _, _| {},
            );
            let acc_row = self.cards_row.children[1].children[1].children[0].clone();
            let cards_el = render_custom_node(
                PanelId(1), 1, "cards", &self.cards_row, None, true, false, &theme, &sel, &cur, |_, _, _| {},
            );
            let bottom_el = render_custom_node(
                PanelId(1), 1, "bottom", &self.bottom_row, None, true, false, &theme, &sel, &cur, |_, _, _| {},
            );
            let acc_row_el = render_custom_node(
                PanelId(1), 1, "accrow", &acc_row, None, true, false, &theme, &sel, &cur, |_, _, _| {},
            );
            let cards_narrow_el = render_custom_node(
                PanelId(1), 1, "cards_narrow", &self.cards_row, None, true, false, &theme, &sel, &cur, |_, _, _| {},
            );
            let scroll_cards_el = render_custom_node(
                PanelId(1), 1, "sc_cards", &self.cards_row, None, true, false, &theme, &sel, &cur, |_, _, _| {},
            );
            let scroll_bottom_el = render_custom_node(
                PanelId(1), 1, "sc_bottom", &self.bottom_row, None, true, false, &theme, &sel, &cur, |_, _, _| {},
            );
            div()
                .w(px(760.0))
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                // Constrained scrollable viewport (height 240px < total content ~295px) matching `workspace.rs`:
                // verifies children inside `Column` are never flex-shrunk into overlapping siblings!
                .child(
                    div()
                        .id("test-scroll-box")
                        .w_full()
                        .h(px(240.0))
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(12.0))
                                .child(probe_layout(scroll_cards_el, move |b, _, _, _| {
                                    m5.borrow_mut().push(("scroll_cards", b));
                                }))
                                .child(probe_layout(scroll_bottom_el, move |b, _, _, _| {
                                    m6.borrow_mut().push(("scroll_bottom", b));
                                })),
                        ),
                )
                .child(probe_layout(cards_el, move |b, _, _, _| {
                    m1.borrow_mut().push(("cards_row", b));
                }))
                .child(probe_layout(bottom_el, move |b, _, _, _| {
                    m2.borrow_mut().push(("bottom_row", b));
                }))
                .child(
                    div()
                        .w(px(350.0))
                        .flex()
                        .flex_col()
                        .child(probe_layout(acc_row_el, move |b, _, _, _| {
                            m3.borrow_mut().push(("standalone_acc_row", b));
                        })),
                )
                .child(
                    div()
                        .w(px(380.0))
                        .flex()
                        .flex_col()
                        .child(probe_layout(cards_narrow_el, move |b, _, _, _| {
                            m4.borrow_mut().push(("cards_row_narrow", b));
                        })),
                )
                .child(root_el)
        }
    }

    let (_view, vcx) = cx.add_window_view(|_, _| ProbeView {
        cards_row,
        bottom_row,
        measured: measured.clone(),
    });
    vcx.simulate_resize(size(px(840.0), px(1100.0)));
    vcx.simulate_frame();

    let rows = measured.borrow().clone();
    let get = |name: &str| rows.iter().find(|(n, _)| *n == name).unwrap().1;
    let acc_h: f32 = get("standalone_acc_row").size.height.into();
    let cards_b = get("cards_row");
    let bottom_b = get("bottom_row");
    let narrow_b = get("cards_row_narrow");
    let sc_cards_b = get("scroll_cards");
    let sc_bottom_b = get("scroll_bottom");

    assert!(
        acc_h < 32.0,
        "account email+counter row must be single-line (<32px), got {acc_h:.1}px"
    );
    assert!(
        f32::from(cards_b.size.height) < 260.0,
        "cards_row height exploded to {:.1}px (counter wrapped vertically)",
        f32::from(cards_b.size.height)
    );
    assert!(
        f32::from(narrow_b.size.height) < 260.0,
        "narrow cards_row height exploded to {:.1}px",
        f32::from(narrow_b.size.height)
    );
    assert!(
        f32::from(bottom_b.origin.y) >= f32::from(cards_b.origin.y) + f32::from(cards_b.size.height) - 0.5,
        "bottom_row overlapped cards_row"
    );
    assert!(
        f32::from(sc_bottom_b.origin.y)
            >= f32::from(sc_cards_b.origin.y) + f32::from(sc_cards_b.size.height) + 10.0,
        "scrollable column vertically squished cards_row into bottom_row (cards_bottom={:.1}, bottom_y={:.1})",
        f32::from(sc_cards_b.origin.y) + f32::from(sc_cards_b.size.height),
        f32::from(sc_bottom_b.origin.y)
    );
}

#[gpui::test]
fn custom_panel_wrap_cards_composite_list_layout_click_and_scroll(cx: &mut TestAppContext) {
    use gpui::{Modifiers, ParentElement, ScrollDelta, ScrollWheelEvent, Styled, TouchPhase, point, px, size};
    use superapp_core::{CustomNodeKind, CustomPanelBrick, CustomPanelCapability, PanelKey};
    use superapp_custom_panels::{
        CreateCustomPanelInput, CustomPanelConfig, CustomPanelEngine, CustomPanelsDb,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let code_js = r#"
import { View, header, col, row, wrap, card, text, badge, metric, button, tabs, listView, divider } from "superapp/ui";

const CATS = [
  { id: "gh_noise", label: "GitHub noise", n: 151, u: 145, rec: "trash" },
  { id: "promo", label: "Newsletters & promos", n: 204, u: 171, rec: "trash" },
  { id: "social", label: "Social", n: 28, u: 22, rec: "trash" },
  { id: "alerts", label: "Monitoring alerts", n: 26, u: 23, rec: "trash" },
  { id: "shipping", label: "Orders & shipping", n: 38, u: 20, rec: "trash" },
  { id: "auth", label: "Login codes & links", n: 7, u: 1, rec: "trash" },
  { id: "receipts", label: "Receipts & invoices", n: 33, u: 26, rec: "archive" },
  { id: "notices", label: "Service notices", n: 42, u: 36, rec: "review" },
  { id: "gh_mine", label: "GitHub: yours", n: 10, u: 4, rec: "review" },
  { id: "people", label: "People & work", n: 28, u: 13, rec: "review" },
];

export default class InboxCleanup extends View {
  init() {
    this.sel = "gh_noise";
    this.tab = "threads";
    this.clicks = 0;
  }
  select(cx, id) {
    this.sel = id;
    this.clicks += 1;
    cx.notify();
  }
  renderCard(c) {
    const active = c.id === this.sel;
    return card([
      text(c.label, { weight: "semibold", truncate: true }),
      text(`${c.n} threads · ${c.u} unread`, { ink: "muted", size: "sm" }),
      badge(c.rec === "trash" ? "safe to trash" : c.rec === "archive" ? "archive" : "review", {
        tone: c.rec === "trash" ? "alert" : c.rec === "review" ? "signal" : "neutral",
      }),
    ], { surface: active ? "cursor" : "surface", border: true, p: 8, gap: 4, radius: 4, onClick: (cx) => this.select(cx, c.id) });
  }
  render() {
    const rows = Array.from({ length: 40 }, (_, i) => ({
      key: `${this.sel}-${i}`,
      title: `${this.sel} thread #${i}`,
      subtitle: `Sender ${i} — snippet preview`,
      meta: "Dec 4",
    }));
    return [
      header("Inbox Cleanup", {
        stats: [
          { label: "sel", value: this.sel },
          { label: "clicks", value: String(this.clicks) },
        ],
      }),
      row([
        metric({ label: "Inbox threads", value: "567", detail: "461 unread" }),
        metric({ label: "Safe to trash", value: "454", detail: "80% of inbox", tone: "alert" }),
        metric({ label: "Needs a look", value: "80", detail: "notices · people", tone: "signal" }),
      ], { gap: 8 }),
      wrap(CATS.map((c) => this.renderCard(c)), { gap: 8 }),
      divider(),
      col([
        text(`Selected: ${this.sel}`, { size: "lg", weight: "semibold" }),
        wrap([
          button("Trash all", { tone: "strong", onClick: (cx) => { this.clicks += 100; cx.notify(); } }),
          button("Archive all", { onClick: (cx) => { this.clicks += 10; cx.notify(); } }),
        ], { gap: 8 }),
        tabs({
          items: [{ id: "threads", label: "Threads" }, { id: "senders", label: "Senders" }],
          activeId: this.tab,
          onSelect: (cx, ev) => { this.tab = ev.id; cx.notify(); },
        }),
      ], { gap: 6 }),
      listView({
        id: `cleanup_${this.sel}`,
        placeholder: "Filter threads…",
        rows,
      }),
    ];
  }
}
"#;
    let db = CustomPanelsDb::open(&db_path).unwrap();
    db.create_panel(CreateCustomPanelInput {
        slug: "inbox-cleanup".into(),
        title: "Inbox Cleanup".into(),
        subtitle: String::new(),
        description: String::new(),
        kind_label: "Mail".into(),
        default_width: 8,
        launcher_visible: true,
        capabilities: vec![CustomPanelCapability::Kv],
        code_js: code_js.into(),
        note: "regression".into(),
    })
    .unwrap();
    drop(db);

    let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
    let cfg = CustomPanelConfig::for_test(dir.path().to_path_buf(), false);
    let engine = Arc::new(
        CustomPanelEngine::start(cfg, move || {
            let _ = wake_tx.try_send(());
        })
        .unwrap(),
    );

    let mut state = ShellState::demo();
    state.launch_into_new_locus(PanelKey::new("custom.inbox-cleanup", ""));
    state.toggle_fullscreen();
    let pid = state.focused_panel_id().unwrap();

    let probe = superapp_desktop::DesktopTestProbe::new();
    cx.set_global(probe.clone());
    let deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled).with_custom_panel_mode(
        CustomPanelRuntimeMode::Injected {
            engine: Arc::clone(&engine),
            wake_rx: Some(wake_rx),
        },
    );
    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1000.0), px(895.0)));
    engine.wait_idle(std::time::Duration::from_secs(5)).unwrap();
    vcx.run_until_parked();
    vcx.simulate_frame();

    // 1. Regression check for GPUI TextLayout stale wrap_width cache + composite ListView height:
    //    `wrap([card x 10])` must stay compact (~185px, NEVER ~985px) and ListView below it must
    //    remain visible with a healthy bounded viewport height (NEVER crushed to <= 0px!).
    let p_snap = probe.snapshot();
    let lv_bounds = p_snap
        .list_viewports
        .get(&pid)
        .copied()
        .expect("composite custom panel listView viewport must be probed");
    assert!(
        f32::from(lv_bounds.origin.y) < 620.0,
        "wrap cards exploded vertically and pushed listView off-screen: {lv_bounds:?}"
    );
    assert!(
        f32::from(lv_bounds.size.height) >= 160.0,
        "composite custom panel listView viewport must stay bounded & visible: {lv_bounds:?}"
    );

    // 2. Verify clicking a wrapped card selects it cleanly AND does NOT trigger SelectableText
    //    selection inside clickable cards.
    let click_pt = point(px(235.0), px(235.0));
    vcx.simulate_mouse_move(click_pt, None, Modifiers::none());
    vcx.simulate_frame();
    vcx.simulate_click(click_pt, Modifiers::none());
    vcx.simulate_frame();
    engine.wait_idle(std::time::Duration::from_secs(5)).unwrap();
    vcx.run_until_parked();
    vcx.simulate_frame();

    let snap_after = shell
        .read_with(vcx, |s, _| {
            s.state().store.custom_snapshots.get(&pid.0).cloned()
        })
        .expect("snapshot after card click");
    let header_stats = match snap_after.bricks.first() {
        Some(CustomPanelBrick::Header { stats, .. }) => stats.clone(),
        other => panic!("expected Header brick, got {other:?}"),
    };
    assert!(
        header_stats
            .iter()
            .any(|s| s.label == "sel" && s.value == "promo"),
        "clicking Newsletters & promos card should select 'promo', got stats={header_stats:?}"
    );

    // 3. Even on a short/narrow window (620x520) where dashboard bricks + action bar + listView
    //    exceed viewport height, the outer panel body MUST remain vertically scrollable so controls
    //    and the listView scroll cleanly into view!
    vcx.simulate_resize(size(px(620.0), px(520.0)));
    vcx.simulate_frame();
    let lv_before_scroll = probe.snapshot().list_viewports.get(&pid).copied().unwrap();
    vcx.simulate_event(ScrollWheelEvent {
        position: point(px(300.0), px(220.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-480.0))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
    });
    vcx.simulate_frame();
    let lv_after_scroll = probe.snapshot().list_viewports.get(&pid).copied().unwrap();
    assert!(
        f32::from(lv_after_scroll.origin.y) < f32::from(lv_before_scroll.origin.y) - 200.0,
        "outer composite custom panel must scroll down to reveal listView: before={lv_before_scroll:?} after={lv_after_scroll:?}"
    );
    assert!(
        f32::from(lv_after_scroll.size.height) >= 160.0,
        "listView must become visibly exposed after scrolling down on narrow/short window: {lv_after_scroll:?}"
    );

    // 4. Direct layout & selection probe on `wrap([card x 10])`:
    //    - Total wrap height at 936px width stays compact (< 240px, NOT ~985px)
    //    - Clicking subtitle text inside a clickable card triggers onClick without setting text selection
    let wrap_node = snap_after
        .bricks
        .iter()
        .find_map(|b| match b {
            CustomPanelBrick::Custom(n) if matches!(n.kind, CustomNodeKind::Wrap) => {
                Some(n.clone())
            }
            _ => None,
        })
        .expect("wrap node");
    let measured =
        std::rc::Rc::new(std::cell::RefCell::new(Vec::<gpui::Bounds<gpui::Pixels>>::new()));
    let clicked = std::rc::Rc::new(std::cell::RefCell::new(Vec::<u64>::new()));
    let selection = std::rc::Rc::new(std::cell::RefCell::new(
        superapp_desktop::selectable::TextSelectionState::default(),
    ));
    struct WrapProbe {
        node: superapp_core::CustomUiNode,
        measured: std::rc::Rc<std::cell::RefCell<Vec<gpui::Bounds<gpui::Pixels>>>>,
        clicked: std::rc::Rc<std::cell::RefCell<Vec<u64>>>,
        selection: superapp_desktop::selectable::SharedSelection,
    }
    impl gpui::Render for WrapProbe {
        fn render(
            &mut self,
            _w: &mut gpui::Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let theme = superapp_desktop::theme::Theme::monochrome();
            let cur = std::rc::Rc::new(std::cell::RefCell::new(
                superapp_desktop::text_input::TextCursorState::default(),
            ));
            let clicked = self.clicked.clone();
            let el = superapp_desktop::render_custom::render_custom_node(
                superapp_core::PanelId(1),
                1,
                "wrap-probe",
                &self.node,
                None,
                true,
                true,
                &theme,
                &self.selection,
                &cur,
                move |ev, _, _| {
                    if let superapp_desktop::render_ui::BlockEvent::CustomPanelCallback {
                        callback_id,
                        ..
                    } = ev
                    {
                        clicked.borrow_mut().push(callback_id);
                    }
                },
            );
            let m = self.measured.clone();
            gpui::div()
                .w(px(936.0))
                .h(px(900.0))
                .font_family(superapp_desktop::theme::FONT_SANS)
                .flex()
                .flex_col()
                .child(
                    gpui::div()
                        .flex_1()
                        .w_full()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(14.0))
                        .child(superapp_desktop::test_probe::probe_layout(
                            el,
                            move |b, _, _, _| {
                                m.borrow_mut().push(b);
                            },
                        ))
                        .child(gpui::div().flex_1().min_h_0()),
                )
        }
    }
    let (_wv, wvcx) = cx.add_window_view(|_, _| WrapProbe {
        node: wrap_node,
        measured: measured.clone(),
        clicked: clicked.clone(),
        selection: selection.clone(),
    });
    wvcx.simulate_resize(size(px(936.0), px(900.0)));
    wvcx.simulate_frame();

    let wrap_bounds = *measured.borrow().last().expect("wrap bounds");
    assert!(
        f32::from(wrap_bounds.size.height) < 240.0,
        "10 wrapped cards at 936px width must stay compact (~185px), got {wrap_bounds:?}"
    );

    // Click right on the subtitle line of card 1 ("204 threads · 171 unread"):
    let subtitle_pt = point(px(230.0), px(38.0));
    wvcx.simulate_mouse_move(subtitle_pt, None, Modifiers::none());
    wvcx.simulate_frame();
    wvcx.simulate_click(subtitle_pt, Modifiers::none());
    wvcx.simulate_frame();
    assert!(
        !clicked.borrow().is_empty(),
        "clicking subtitle inside clickable card must fire onClick"
    );
    assert!(
        selection.borrow().active_block.is_none(),
        "clickable card text must not activate SelectableText drag/selection"
    );

    engine.shutdown();
}

#[gpui::test]
fn custom_panel_actions_mail_trash_commits_sqlite_before_resolving_so_immediate_sql_reload_updates(
    cx: &mut TestAppContext,
) {
    use mail_test_support::{MockJmapEmail, MockJmapServer};
    use superapp_core::{CustomPanelBrick, CustomPanelCapability, Effect, PanelKey};
    use superapp_custom_panels::{
        CreateCustomPanelInput, CustomPanelConfig, CustomPanelEngine, CustomPanelsDb,
    };
    use superapp_mail::{MailEngine, MailEngineConfig, MemoryCredentialStore};

    let jmap = MockJmapServer::start();
    for (eid, tid, from_email, subject) in [
        ("em-gh-1", "th-gh-1", "notifications@github.com", "CI failed #1"),
        ("em-gh-2", "th-gh-2", "notifications@github.com", "PR merged #2"),
        ("em-human-1", "th-human-1", "alice@stelaxis.com", "Lunch tomorrow"),
    ] {
        let mut m = MockJmapEmail::simple(eid, tid, "mb-inbox", subject, 1_730_000_000_000, true);
        m.from_email = from_email.into();
        jmap.insert_email(m, false);
    }

    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();

    let cp_db = CustomPanelsDb::open(&db_path).unwrap();
    cp_db
        .create_panel(CreateCustomPanelInput {
            slug: "cleanup-fence-test".into(),
            title: "Cleanup Fence".into(),
            subtitle: String::new(),
            description: String::new(),
            kind_label: "Mail".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: vec![
                CustomPanelCapability::SqlRead,
                CustomPanelCapability::Actions,
            ],
            code_js: r#"
import { View, header, button } from "superapp/ui";
import { sql, actions } from "superapp";

export default class CleanupFence extends View {
  init() {
    this.load();
  }
  load() {
    const r = sql.query("SELECT id, from_email FROM threads WHERE folder = 'inbox'");
    this.inboxTotal = r.rows.length;
    this.ghIds = r.rows.filter((x) => x.from_email === "notifications@github.com").map((x) => String(x.id));
  }
  trashGithub(cx) {
    const ids = [...this.ghIds];
    cx.spawn(async (cx) => {
      await actions.call("mail.trash", { thread_ids: ids });
      // Must immediately observe the trashed threads in SQLite without racing MailEngine!
      this.load();
      cx.notify();
    });
  }
  render() {
    return [
      header("Cleanup Fence", {
        stats: [
          { label: "inbox", value: String(this.inboxTotal) },
          { label: "gh", value: String(this.ghIds.length) },
        ],
      }),
      button("Trash GitHub", { tone: "strong", onClick: (cx) => this.trashGithub(cx) }),
    ];
  }
}
"#
            .into(),
            note: "fence test".into(),
        })
        .unwrap();
    drop(cp_db);

    let (mail_wake_tx, mail_wake_rx) = smol::channel::bounded::<()>(1);
    let mut mail_cfg = MailEngineConfig::for_test(data_dir.clone(), cache_dir);
    mail_cfg.fastmail_session_url = Some(jmap.session_url());
    let mail_engine = Arc::new(
        MailEngine::start(mail_cfg, Arc::new(MemoryCredentialStore::default()), move || {
            let _ = mail_wake_tx.try_send(());
        })
        .unwrap(),
    );
    mail_engine.dispatch_effect(
        Some(1),
        Effect::MailAddFastmailAccount {
            token: "fence-e2e-token".into(),
            display_name: "Fence Fastmail".into(),
        },
    );
    mail_engine.wait_idle(Duration::from_secs(10)).unwrap();

    let (cp_wake_tx, cp_wake_rx) = smol::channel::bounded::<()>(1);
    let cp_cfg = CustomPanelConfig::for_test(data_dir, false);
    let cp_engine = Arc::new(
        CustomPanelEngine::start(cp_cfg, move || {
            let _ = cp_wake_tx.try_send(());
        })
        .unwrap(),
    );

    let mut state = ShellState::demo();
    state.launch_into_new_locus(PanelKey::new("custom.cleanup-fence-test", ""));
    let pid = state.focused_panel_id().unwrap();

    let deps = ShellDeps::for_test(
        state,
        MailRuntimeMode::Injected {
            engine: Arc::clone(&mail_engine),
            wake_rx: Some(mail_wake_rx),
            poll_interval: None,
        },
    )
    .with_custom_panel_mode(CustomPanelRuntimeMode::Injected {
        engine: Arc::clone(&cp_engine),
        wake_rx: Some(cp_wake_rx),
    });

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1000.0), px(720.0)));

    // Wait for both MailEngine hydration and CustomPanelEngine initial snapshot.
    let deadline = Instant::now() + Duration::from_secs(5);
    let (gen0, btn_cb) = loop {
        vcx.run_until_parked();
        vcx.simulate_frame();
        let ready = shell.read_with(vcx, |s, _| {
            if !s.state().store.mail_live_mode || s.state().store.mail.threads.len() < 3 {
                return None;
            }
            let snap = s.state().store.custom_snapshots.get(&pid.0)?;
            let btn_cb = snap.bricks.iter().find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match n.kind {
                    superapp_core::CustomNodeKind::Button { on_click, .. } => Some(on_click),
                    _ => None,
                },
                _ => None,
            })?;
            Some((snap.generation, btn_cb, snap.bricks.first().cloned()))
        });
        if let Some((g, cb, hdr)) = ready {
            assert!(
                format!("{hdr:?}").contains("\"inbox\"") && format!("{hdr:?}").contains("\"3\""),
                "expected 3 inbox threads initially: {hdr:?}"
            );
            break (g, cb);
        }
        assert!(Instant::now() < deadline, "timed out waiting for initial mount");
        std::thread::sleep(Duration::from_millis(10));
    };

    // Dispatch button click -> triggers `await actions.call("mail.trash", ...)` + immediate `this.load()`.
    shell.update(vcx, |s, cx| {
        assert!(s.state_mut().dispatch_custom_panel_event(pid, gen0, btn_cb, "{}".into()));
        s.notify_state_changed_now(cx);
    });

    // The very next snapshot emitted after `this.load()` MUST show inbox=1, gh=0!
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        vcx.run_until_parked();
        vcx.simulate_frame();
        let stats = shell.read_with(vcx, |s, _| {
            s.state()
                .store
                .custom_snapshots
                .get(&pid.0)
                .and_then(|snap| match snap.bricks.first() {
                    Some(CustomPanelBrick::Header { stats, .. }) => Some(stats.clone()),
                    _ => None,
                })
        });
        if let Some(st) = stats
            && st.iter().any(|x| x.label == "inbox" && x.value == "1")
            && st.iter().any(|x| x.label == "gh" && x.value == "0")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "custom panel did not observe mail.trash SQLite update immediately after actions.call!"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    mail_engine.wait_idle(Duration::from_secs(5)).unwrap();
    cp_engine.shutdown();
}

fn start_mock_anthropic_server_recording(
    sse_turns: Vec<String>,
) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock anthropic");
    let addr = listener.local_addr().unwrap();
    let idx = Arc::new(AtomicUsize::new(0));
    let turns = Arc::new(sse_turns);
    let recorded = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorded_bg = Arc::clone(&recorded);

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 65536];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let mut raw = String::from_utf8_lossy(&buf[..n]).to_string();
            let body_str = if let Some((hdr, body_part)) = raw.split_once("\r\n\r\n") {
                let cl: usize = hdr
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut collected = body_part.to_string();
                while collected.len() < cl {
                    let mut more = [0u8; 8192];
                    match stream.read(&mut more) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => collected.push_str(&String::from_utf8_lossy(&more[..k])),
                    }
                }
                collected
            } else {
                raw.clear();
                String::new()
            };
            recorded_bg.lock().unwrap().push(body_str);
            let i = idx.fetch_add(1, Ordering::SeqCst);
            let body = turns
                .get(i)
                .cloned()
                .unwrap_or_else(|| turns.last().cloned().unwrap_or_default());
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    (format!("http://{}", addr), recorded)
}

#[gpui::test]
fn desktop_reactive_sql_panel_ai_links_structured_json_and_native_approvals_e2e(
    cx: &mut TestAppContext,
) {
    use superapp_core::{CustomPanelCapability, GlobalAlertAction};
    use superapp_custom_panels::{CreateCustomPanelInput, CustomPanelsDb};

    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).expect("ensure db");

    // Seed initial note row in superapp.db.
    {
        let notes_db = superapp_notes::NotesDb::open(&db_path).expect("open NotesDb");
        notes_db
            .create_note("# First Live Note\nInitial body")
            .expect("seed note 1");
    }

    let code_js = r#"
import { ai } from "superapp";
import { View, header, col, row, metric, button, text } from "superapp/ui";

export default class TriageAi extends View {
  init(_props, cx) {
    this.watchFires = 0;
    this.latestTitle = "none";
    this.jsonSummary = "pending";
    this.jsonCount = -1;
    this.approvalOutcome = "idle";
    this.notesLive = cx.sql.live("SELECT id, title FROM notes WHERE trashed_ms IS NULL ORDER BY created_ms ASC", [], { debounceMs: 10 });
    cx.sql.watch(
      "SELECT title FROM notes WHERE trashed_ms IS NULL ORDER BY created_ms DESC, id DESC LIMIT 1",
      [],
      (wcx, res, _prev) => {
        this.watchFires += 1;
        this.latestTitle = res.rows[0] ? String(res.rows[0].title) : "empty";
        wcx.notify();
      },
      { debounceMs: 10, fireImmediately: false }
    );
  }
  title() { return "Triage AI"; }
  render() {
    const noteCount = this.notesLive.rows ? this.notesLive.rows.length : 0;
    return [
      header("Triage AI"),
      col([
        row([
          metric({ label: "Notes", value: String(noteCount) }),
          metric({ label: "WatchFires", value: String(this.watchFires) }),
          metric({ label: "LatestNote", value: this.latestTitle }),
        ], { gap: 8 }),
        row([
          metric({ label: "JsonSummary", value: this.jsonSummary }),
          metric({ label: "JsonCount", value: String(this.jsonCount) }),
          metric({ label: "ApprovalOutcome", value: this.approvalOutcome }),
        ], { gap: 8 }),
        row([
          button("Summarize JSON", {
            onClick: async (cx) => {
              const res = await ai.ask({
                prompt: "Summarize superapp://panel/mail.inbox/all",
                model: "haiku",
                format: {
                  type: "json",
                  schema: {
                    type: "object",
                    properties: {
                      summary: { type: "string" },
                      count: { type: "number" }
                    },
                    required: ["summary", "count"]
                  }
                }
              });
              this.jsonSummary = String(res.data.summary);
              this.jsonCount = Number(res.data.count);
              cx.notify();
            },
          }),
          button("Run Gated Action", {
            onClick: async (cx) => {
              const res = await ai.ask({
                prompt: "Send ops digest email to team@example.com",
                model: "sonnet",
                tools: "full",
              });
              this.approvalOutcome = String(res.text);
              cx.notify();
            },
          }),
        ], { gap: 8 }),
        text("ai=" + String(ai.available) + " actions=" + String(ai.actionsAvailable)),
      ], { gap: 8 }),
    ];
  }
}
"#;

    let cp_db = CustomPanelsDb::open(&db_path).expect("open CustomPanelsDb");
    cp_db
        .create_panel(CreateCustomPanelInput {
            slug: "triage-ai".into(),
            title: "Triage AI".into(),
            subtitle: "Reactive SQL + Panel AI E2E".into(),
            description: String::new(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: vec![
                CustomPanelCapability::SqlRead,
                CustomPanelCapability::Kv,
                CustomPanelCapability::Ai,
                CustomPanelCapability::AiActions,
            ],
            code_js: code_js.into(),
            note: "initial".into(),
        })
        .expect("create triage-ai panel");

    // Mock Anthropic turns:
    // Turn 0: structured JSON reply for `Summarize JSON`
    // Turn 1: `mail__send` tool_use (pauses on AskApproval!) for `Run Gated Action`
    // Turn 2: final reply after user refuses `mail__send`
    let (base_url, recorded_reqs) = start_mock_anthropic_server_recording(vec![
        sse_text_turn(r#"{"summary":"Inbox clear","count":2}"#),
        sse_tool_turn(
            "tu_mail_send_1",
            "mail__send_draft",
            r#"{"draft_id":"draft-ops-1"}"#,
        ),
        sse_text_turn("Action refused by user."),
    ]);

    let creds = Arc::new(MemoryAgentCredentialStore::default());
    creds.set_api_key("sk-ant-test-panel-ai").expect("set key");
    let (ag_wake_tx, ag_wake_rx) = smol::channel::bounded::<()>(1);
    let agent_engine = Arc::new(
        AgentEngine::start(
            AgentEngineConfig::for_test(data_dir.clone(), cache_dir, base_url),
            creds,
            None,
            move || {
                let _ = ag_wake_tx.try_send(());
            },
        )
        .expect("start AgentEngine"),
    );

    let (cp_wake_tx, cp_wake_rx) = smol::channel::bounded::<()>(1);
    let cp_engine = Arc::new(
        CustomPanelEngine::start(CustomPanelConfig::for_test(data_dir, true), move || {
            let _ = cp_wake_tx.try_send(());
        })
        .expect("start CustomPanelEngine"),
    );

    let deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_agent_mode(AgentRuntimeMode::Injected {
            engine: Arc::clone(&agent_engine),
            wake_rx: Some(ag_wake_rx),
        })
        .with_custom_panel_mode(CustomPanelRuntimeMode::Injected {
            engine: Arc::clone(&cp_engine),
            wake_rx: Some(cp_wake_rx),
        });

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    vcx.simulate_frame();

    // Open `custom.triage-ai` panel in a new locus.
    let triage_pid = shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("custom.triage-ai", ""));
        let pid = s.state().focused_panel_id().unwrap();
        s.notify_state_changed_now(cx);
        pid
    });

    // 1. Wait for initial reactive SQL mount (`Notes = 1`, `WatchFires = 0`).
    let deadline = Instant::now() + Duration::from_secs(10);
    let (gen0, summarize_cb, gated_cb) = loop {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
            s.poll_custom_panel_runtime_now(cx);
        });
        vcx.simulate_frame();
        let ready = shell.read_with(vcx, |s, _| {
            let view = s.state().panel_view(triage_pid)?;
            if !bricks_contain_metric_value(&view.document.bricks, "1") {
                return None;
            }
            let cb1 = find_button_callback(&view.document.bricks, "Summarize JSON")?;
            let cb2 = find_button_callback(&view.document.bricks, "Run Gated Action")?;
            Some((view.custom_panel_generation, cb1, cb2))
        });
        if let Some(r) = ready {
            break r;
        }
        assert!(Instant::now() < deadline, "timed out waiting for triage-ai mount");
        std::thread::sleep(Duration::from_millis(15));
    };

    // 2. Insert a second live note into superapp.db and notify `cp_engine` -> reactive SQL live + watch fire!
    {
        let notes_db = superapp_notes::NotesDb::open(&db_path).expect("open NotesDb");
        notes_db
            .create_note("# Second Live Note\nReactive body")
            .expect("seed note 2");
    }
    cp_engine.notify_table_slice_changed(&["notes"]);

    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        shell.update(vcx, |s, cx| {
            s.poll_custom_panel_runtime_now(cx);
        });
        vcx.simulate_frame();
        let reacted = shell.read_with(vcx, |s, _| {
            let view = s.state().panel_view(triage_pid)?;
            let has_two = bricks_contain_metric_value(&view.document.bricks, "2");
            let has_title = bricks_contain_metric_value(&view.document.bricks, "Second Live Note");
            Some(has_two && has_title)
        });
        if reacted == Some(true) {
            break;
        }
        if Instant::now() >= deadline {
            let dbg_bricks = shell.read_with(vcx, |s, _| {
                s.state()
                    .panel_view(triage_pid)
                    .map(|v| format!("{:?}", v.document.bricks))
            });
            panic!(
                "reactive SQL live/watch did not update live GPUI panel after notes insert; bricks={dbg_bricks:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    // 3. Click `Summarize JSON` -> calls `ai.ask` with `model: "haiku"`, `format: json`, and inline `superapp://panel/mail.inbox/all` link!
    shell.update(vcx, |s, cx| {
        assert!(
            s.state_mut()
                .dispatch_custom_panel_event(triage_pid, gen0, summarize_cb, "{}".into())
        );
        s.notify_state_changed_now(cx);
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
            s.poll_custom_panel_runtime_now(cx);
        });
        vcx.simulate_frame();
        let done = shell.read_with(vcx, |s, _| {
            let view = s.state().panel_view(triage_pid)?;
            Some(bricks_contain_metric_value(
                &view.document.bricks,
                "Inbox clear",
            ))
        });
        if done == Some(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "panel ai.ask structured JSON result did not render"
        );
        std::thread::sleep(Duration::from_millis(15));
    }

    // Verify outbound Anthropic payload resolved model alias + schema + inline `superapp://panel/mail.inbox/all` link!
    {
        let reqs = recorded_reqs.lock().unwrap();
        assert!(!reqs.is_empty(), "expected Anthropic request");
        let parsed: serde_json::Value = serde_json::from_str(&reqs[0]).expect("valid JSON req");
        assert_eq!(parsed["model"], "claude-haiku-5-5");
        assert_eq!(parsed["output_config"]["format"]["type"], "json_schema");
        let messages_str = parsed["messages"].to_string();
        assert!(
            messages_str.contains("<panel ") && messages_str.contains("mail.inbox(all)"),
            "inline superapp://panel/mail.inbox/all link must be resolved in messages: {messages_str}"
        );
    }

    // Verify panel AI chat is hidden from default `agent.sessions` and visible when filtered with `@panel`!
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("agent.sessions", "all"));
        let sess_pid = s.state().focused_panel_id().unwrap();
        let default_view = s.state().panel_view(sess_pid).unwrap();
        let default_rows = default_view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(lv) => Some(lv.rows.len()),
                _ => None,
            })
            .unwrap_or(0);
        assert_eq!(
            default_rows, 0,
            "panel-origin AI runs must stay hidden from default agent.sessions"
        );
        s.state_mut().set_list_filter_text(sess_pid, "@panel".into());
        let panel_view = s.state().panel_view(sess_pid).unwrap();
        let panel_rows = panel_view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(lv) => Some(lv.rows.len()),
                _ => None,
            })
            .unwrap_or(0);
        assert!(
            panel_rows >= 1,
            "@panel filter must reveal panel-origin AI runs in agent.sessions"
        );
        s.notify_state_changed_now(cx);
    });

    // 4. While custom panel is UNFOCUSED (focus is currently on `agent.sessions` locus!), dispatch `Run Gated Action`!
    shell.update(vcx, |s, cx| {
        assert!(
            s.state_mut()
                .dispatch_custom_panel_event(triage_pid, gen0, gated_cb, "{}".into())
        );
        s.notify_state_changed_now(cx);
    });

    // Wait for `Brick::PanelApprovals` inside `triage_pid` AND unfocused `GlobalAlert`!
    let deadline = Instant::now() + Duration::from_secs(10);
    let (approval_card, alert_id) = loop {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
            s.poll_custom_panel_runtime_now(cx);
        });
        vcx.simulate_frame();
        let found = shell.read_with(vcx, |s, _| {
            let view = s.state().panel_view(triage_pid)?;
            let card = view.document.bricks.iter().find_map(|b| match b {
                Brick::PanelApprovals(cards) => cards.first().cloned(),
                _ => None,
            })?;
            let aid = s.state().global_alerts.iter().find_map(|a| match &a.action {
                GlobalAlertAction::FocusPanelOrOpen { panel_id, .. }
                    if *panel_id == triage_pid.0 =>
                {
                    Some(a.id)
                }
                _ => None,
            })?;
            Some((card, aid))
        });
        if let Some(pair) = found {
            break pair;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Brick::PanelApprovals and unfocused GlobalAlert"
        );
        std::thread::sleep(Duration::from_millis(15));
    };

    assert_eq!(approval_card.action_name, "mail.send_draft");
    assert!(approval_card.origin_label.contains("custom.triage-ai"));
    assert!(
        approval_card
            .input_fields
            .iter()
            .any(|(k, v)| k == "Origin Panel" && v.contains("custom.triage-ai")),
        "expected Origin Panel provenance field: {:?}",
        approval_card.input_fields
    );

    // Clicking the GlobalAlert ("Review") focuses back onto the custom panel!
    shell.update(vcx, |s, cx| {
        s.state_mut().trigger_global_alert(alert_id);
        assert_eq!(s.state().focused_panel_id(), Some(triage_pid));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    // Verify Overview miniature renders cleanly with active `Brick::PanelApprovals`!
    shell.update(vcx, |s, cx| {
        s.state_mut().toggle_overview();
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    shell.update(vcx, |s, cx| {
        s.state_mut().toggle_overview();
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    // Refuse the approval card -> card disappears, run resumes and finishes, JS Promise resolves!
    shell.update(vcx, |s, cx| {
        s.state_mut().resolve_agent_approval(
            approval_card.chat_id.clone(),
            approval_card.run_id.clone(),
            approval_card.call_id.clone(),
            false,
        );
        s.notify_state_changed_now(cx);
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
            s.poll_custom_panel_runtime_now(cx);
        });
        vcx.simulate_frame();
        let finished = shell.read_with(vcx, |s, _| {
            let view = s.state().panel_view(triage_pid)?;
            let no_approvals = !view
                .document
                .bricks
                .iter()
                .any(|b| matches!(b, Brick::PanelApprovals(_)));
            let outcome_ok =
                bricks_contain_metric_value(&view.document.bricks, "Action refused by user.");
            Some(no_approvals && outcome_ok)
        });
        if finished == Some(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for refused panel AI approval to complete"
        );
        std::thread::sleep(Duration::from_millis(15));
    }

    cp_engine.shutdown();
}
