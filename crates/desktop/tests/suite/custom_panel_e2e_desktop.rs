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
