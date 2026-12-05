//! Layer 3 GPUI `VisualTestContext` E2E tests for the macOS Terminal app:
//! 1. Zero-click typing (`EntityInputHandler` + `on_key_down`), live VT output, inline Find bar
//!    (`Cmd+F` focus isolation + `Esc` dismiss), Fullscreen `Esc` passthrough vs `Shift+Cmd+F`
//!    exit, `Cmd+I` live `PanelContext` excerpt copy, and `Cmd+W` immediate session teardown.
//! 2. `Cmd+Click` link launch (`https://` opened via `RecordingOsHooks`, `file://` rejected) and
//!    full-stack `AgentEngine` <-> `DesktopTerminalReadBridge` integration (`terminal.list`,
//!    `terminal.read`, and `panels.close` safety refusal on open terminals).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use gpui::{Modifiers, MouseButton, TestAppContext, point, px, size};
use superapp_agents::{
    AgentCredentialStore, AgentEngine, AgentEngineConfig, MemoryAgentCredentialStore,
};
use superapp_core::{AgentCallStatus, AgentRunStatus, PanelKey, ShellState};
use superapp_desktop::{
    AgentRuntimeMode, MailRuntimeMode, RecordingOsHooks, ShellDeps, SuperappShell,
    TerminalRuntimeMode,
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

fn wait_for_terminal_output(
    shell: &gpui::Entity<SuperappShell>,
    vcx: &mut gpui::VisualTestContext,
    pid: superapp_core::PanelId,
    needle: &str,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        shell.update(vcx, |s, cx| s.poll_terminal_metadata_now(cx));
        vcx.simulate_frame();
        let text = shell.read_with(vcx, |s, _| {
            s.terminal_session_for_panel(pid)
                .and_then(|sess| sess.read_output(100, 16_384, false).ok())
                .map(|o| o.text)
                .unwrap_or_default()
        });
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for terminal output containing {needle:?}; last output:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[gpui::test]
fn terminal_zero_click_typing_find_bar_fullscreen_esc_context_and_close(cx: &mut TestAppContext) {
    let deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_terminal_mode(TerminalRuntimeMode::Demo);
    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_resize(size(px(1280.0), px(720.0)));
    vcx.simulate_frame();

    // Open fresh terminal in a new Locus.
    let term_pid = shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("terminal.session", "new"));
        s.notify_state_changed_now(cx);
        s.state().focused_panel_id().unwrap()
    });
    vcx.simulate_frame();

    // Wait for initial Demo prompt.
    wait_for_terminal_output(&shell, vcx, term_pid, "Demo shell:");

    // Zero-click typing: send `echo hello_superapp` + Enter directly without clicking.
    vcx.simulate_keystrokes("e c h o space h e l l o _ s u p e r a p p enter");
    vcx.simulate_frame();

    let out = wait_for_terminal_output(&shell, vcx, term_pid, "hello_superapp");
    assert!(
        out.lines().any(|l| l.trim() == "hello_superapp"),
        "Demo shell must echo hello_superapp on its own output line; got:\n{out}"
    );

    // `Cmd+F` opens inline Find bar and isolates typing from PTY.
    vcx.simulate_keystrokes("cmd-f");
    vcx.simulate_frame();
    assert!(
        shell.read_with(vcx, |s, _| s.state().focused_terminal_find_focused()),
        "Cmd+F must focus the inline terminal Find bar"
    );
    vcx.simulate_keystrokes("h e l l o");
    vcx.simulate_frame();
    let find_q = shell.read_with(vcx, |s, _| {
        s.state()
            .terminal_find_query(term_pid)
            .unwrap_or("")
            .to_string()
    });
    assert_eq!(find_q, "hello", "Find bar query must capture typed chars via EntityInputHandler");

    // Verify native IME composition & commit routes into the focused Find bar cleanly.
    vcx.update(|window, app| {
        shell.update(app, |s, cx| {
            use gpui::EntityInputHandler;
            s.replace_and_mark_text_in_range(None, "_su", None, window, cx);
            s.replace_text_in_range(None, "_superapp", window, cx);
        });
    });
    vcx.simulate_frame();
    let find_q_after_ime = shell.read_with(vcx, |s, _| {
        s.state()
            .terminal_find_query(term_pid)
            .unwrap_or("")
            .to_string()
    });
    assert_eq!(
        find_q_after_ime, "hello_superapp",
        "Native IME commit must append cleanly into focused Find bar query"
    );

    // Wait for search count to populate in metadata.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        shell.update(vcx, |s, cx| s.poll_terminal_metadata_now(cx));
        vcx.simulate_frame();
        let found = shell.read_with(vcx, |s, _| {
            s.terminal_session_for_panel(term_pid)
                .and_then(|sess| sess.snapshot().meta.found)
        });
        if found.is_some_and(|(_, total)| total >= 1) {
            break;
        }
        assert!(Instant::now() < deadline, "expected >= 1 search match for 'hello'");
        std::thread::sleep(Duration::from_millis(15));
    }

    // `Esc` dismisses Find bar and returns focus to grid.
    vcx.simulate_keystrokes("escape");
    vcx.simulate_frame();
    assert!(
        !shell.read_with(vcx, |s, _| s.state().focused_terminal_find_focused()),
        "Esc must dismiss terminal Find bar"
    );

    // `Shift+Cmd+F` enters Fullscreen on the terminal; `Esc` MUST go to PTY (not exit Fullscreen!).
    vcx.simulate_keystrokes("shift-cmd-f");
    vcx.simulate_frame();
    assert!(
        shell.read_with(vcx, |s, _| s.state().fullscreen_panel == Some(term_pid)),
        "Shift+Cmd+F must enter Fullscreen on terminal"
    );
    vcx.simulate_keystrokes("escape");
    vcx.simulate_frame();
    assert!(
        shell.read_with(vcx, |s, _| s.state().fullscreen_panel == Some(term_pid)),
        "Esc inside a focused Fullscreen terminal must go to PTY, NOT exit Fullscreen"
    );
    vcx.simulate_keystrokes("shift-cmd-f");
    vcx.simulate_frame();
    assert!(
        shell.read_with(vcx, |s, _| s.state().fullscreen_panel.is_none()),
        "Shift+Cmd+F must exit Fullscreen cleanly"
    );

    // `Cmd+I` copies live PanelContext including bounded terminal output excerpt.
    vcx.simulate_keystrokes("cmd-i");
    vcx.simulate_frame();
    let copied = vcx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(
        copied.contains("hello_superapp"),
        "Cmd+I copied PanelContext must include live terminal output; got:\n{copied}"
    );

    // `Cmd+W` closes the terminal panel and immediately destroys its TerminalSession.
    vcx.simulate_keystrokes("cmd-w");
    vcx.simulate_frame();
    assert!(
        shell.read_with(vcx, |s, _| !s.state().panels.contains_key(&term_pid)),
        "Cmd+W must close the terminal panel"
    );
    assert!(
        shell.read_with(vcx, |s, _| s.terminal_session_for_panel(term_pid).is_none()),
        "closing terminal panel must tear down its session"
    );
}

#[gpui::test]
fn terminal_cmd_click_link_and_agent_read_bridge_and_close_refusal(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    let cache_dir = dir.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    superapp_storage::ensure_unified_db(&data_dir).unwrap();

    // Open a terminal first so we know its panel_id and session_id when scripting the mock agent.
    let hooks = RecordingOsHooks::new();
    let creds = Arc::new(MemoryAgentCredentialStore::default());
    creds.set_api_key("sk-ant-test-term").expect("set key");

    // Pre-scripted mock Anthropic SSE turns:
    // 1. terminal__list
    // 2. terminal__read (using session_id="term-1")
    // 3. panels__close (attempting to close the terminal -> must be REFUSED!)
    // 4. final text answer
    // Note: we fill in panel_id dynamically by using a tiny shared slot? No, first opened terminal
    // in a fresh ShellState::demo() always gets session_id "term-1", and we can verify panel_id too!
    // Even better: call terminal__read with session_id="term-1", and call panels__close after checking
    // the exact panel_id? Let's pre-allocate the terminal in initial_state so we know its exact panel_id!
    let mut initial_state = ShellState::demo();
    initial_state.launch_into_new_locus(PanelKey::new("terminal.session", "new"));
    let term_pid = initial_state.focused_panel_id().unwrap();
    let term_sid = match &initial_state.panels[&term_pid].state {
        superapp_core::PanelState::Terminal { session_id, .. } => session_id.clone(),
        other => panic!("expected Terminal panel, got {other:?}"),
    };

    let base_url = start_mock_anthropic_server(vec![
        sse_tool_turn("tu_tlist", "terminal__list", "{}"),
        sse_tool_turn(
            "tu_tread",
            "terminal__read",
            &serde_json::json!({ "session_id": term_sid, "tail_lines": 50 }).to_string(),
        ),
        sse_tool_turn(
            "tu_tclose",
            "panels__close",
            &serde_json::json!({ "panel_id": term_pid.0 }).to_string(),
        ),
        sse_text_turn("Inspected terminal output; close was refused as expected."),
    ]);

    let (ag_wake_tx, ag_wake_rx) = smol::channel::bounded::<()>(1);
    let agent_engine = Arc::new(
        AgentEngine::start(
            AgentEngineConfig::for_test(data_dir, cache_dir, base_url),
            creds,
            None,
            move || {
                let _ = ag_wake_tx.try_send(());
            },
        )
        .expect("start AgentEngine"),
    );

    let mut deps = ShellDeps::for_test(initial_state, MailRuntimeMode::Disabled)
        .with_terminal_mode(TerminalRuntimeMode::Demo)
        .with_agent_mode(AgentRuntimeMode::Injected {
            engine: Arc::clone(&agent_engine),
            wake_rx: Some(ag_wake_rx),
        });
    deps.os_hooks = hooks.clone();

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    vcx.simulate_frame();

    wait_for_terminal_output(&shell, vcx, term_pid, "Demo shell:");

    // Echo a safe https:// URL and an unsafe file:// URL into the Demo terminal.
    let sess = shell
        .read_with(vcx, |s, _| s.terminal_session_for_panel(term_pid))
        .expect("terminal session mounted");
    sess.send_text("echo https://example.com/terminal-test file:///etc/passwd\r".into(), false);
    wait_for_terminal_output(&shell, vcx, term_pid, "https://example.com/terminal-test");

    // Locate the exact grid row/col of `https://example.com/terminal-test` and `file:///etc/passwd`.
    let (grid_bounds, (cell_w, cell_h)) = shell
        .read_with(vcx, |s, _| s.terminal_grid_geometry(term_pid))
        .expect("terminal grid geometry painted");
    let frame = sess.snapshot().frame;
    let mut https_cell = None;
    let mut file_cell = None;
    for (r_idx, row) in frame.rows_data.iter().enumerate() {
        let row_text: String = row.cells.iter().map(|c| c.text.as_str()).collect();
        if let Some(col) = row_text.find("https://example.com/terminal-test")
            && !row_text.trim_start().starts_with('$')
        {
            https_cell = Some((col + 4, r_idx));
        }
        if let Some(col) = row_text.find("file:///etc/passwd")
            && !row_text.trim_start().starts_with('$')
        {
            file_cell = Some((col + 4, r_idx));
        }
    }
    let (h_col, h_row) = https_cell.expect("https URL must appear in rendered terminal frame");
    let (f_col, f_row) = file_cell.expect("file URL text must appear in rendered terminal frame");

    const GRID_PAD: f32 = 12.0;
    let https_pt = point(
        grid_bounds.origin.x + px(GRID_PAD + (h_col as f32 + 0.5) * cell_w),
        grid_bounds.origin.y + px(GRID_PAD + (h_row as f32 + 0.5) * cell_h),
    );
    let file_pt = point(
        grid_bounds.origin.x + px(GRID_PAD + (f_col as f32 + 0.5) * cell_w),
        grid_bounds.origin.y + px(GRID_PAD + (f_row as f32 + 0.5) * cell_h),
    );

    // Cmd+Click unsafe `file://` -> MUST NOT open.
    vcx.simulate_mouse_down(file_pt, MouseButton::Left, Modifiers::command());
    vcx.simulate_mouse_up(file_pt, MouseButton::Left, Modifiers::command());
    vcx.simulate_frame();
    assert!(
        hooks.opened_urls.lock().unwrap().is_empty(),
        "file:// URL must NEVER be opened by Cmd+Click"
    );

    // Cmd+Click safe `https://` -> MUST open via OsHooks.
    vcx.simulate_mouse_down(https_pt, MouseButton::Left, Modifiers::command());
    vcx.simulate_mouse_up(https_pt, MouseButton::Left, Modifiers::command());
    vcx.simulate_frame();
    assert_eq!(
        hooks.opened_urls.lock().unwrap().as_slice(),
        &["https://example.com/terminal-test".to_string()],
        "Cmd+Click on https:// URL must dispatch to OsHooks::open_url"
    );

    // Now open an Agent chat and run the 3-tool turn (terminal.list -> terminal.read -> panels.close).
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("agent.session", "new"));
        let chat_pid = s.state().focused_panel_id().unwrap();
        assert!(
            s.state_mut()
                .edit_panel_text(chat_pid, "Inspect terminal and try closing it".into())
        );
        assert!(s.state_mut().send_agent_composer(chat_pid));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
            s.poll_terminal_metadata_now(cx);
        });
        vcx.simulate_frame();
        let done = shell.read_with(vcx, |s, _| {
            s.state()
                .store
                .agents
                .chat_details
                .iter()
                .any(|d| d.active_status == AgentRunStatus::Done)
        });
        if done {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for agent run to finish");
        std::thread::sleep(Duration::from_millis(20));
    }

    shell.read_with(vcx, |s, _| {
        let detail = s
            .state()
            .store
            .agents
            .chat_details
            .first()
            .expect("agent chat detail");
        let calls: Vec<_> = detail.turns.iter().flat_map(|t| t.calls.iter()).collect();
        let list_call = calls
            .iter()
            .find(|c| c.action_name == "terminal.list")
            .expect("terminal.list call");
        assert_eq!(list_call.status, AgentCallStatus::Done);
        let list_out = list_call.output_preview.as_deref().unwrap_or("");
        assert!(
            list_out.contains(&term_sid),
            "terminal.list must include {term_sid}; got {list_out}"
        );

        let read_call = calls
            .iter()
            .find(|c| c.action_name == "terminal.read")
            .expect("terminal.read call");
        assert_eq!(read_call.status, AgentCallStatus::Done);
        let read_out = read_call.output_preview.as_deref().unwrap_or("");
        assert!(
            read_out.contains("https://example.com/terminal-test"),
            "terminal.read must return live output from DesktopTerminalReadBridge; got {read_out}"
        );

        let close_call = calls
            .iter()
            .find(|c| c.action_name == "panels.close")
            .expect("panels.close call");
        assert_eq!(
            close_call.status,
            AgentCallStatus::Failed,
            "agents MUST NOT be permitted to close terminal panels"
        );
        assert!(
            s.state().panels.contains_key(&term_pid),
            "terminal panel must remain open after agent panels.close refusal"
        );
    });
}

#[gpui::test]
fn terminal_agent_exec_approval_and_live_execution_e2e(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let cache_dir = tmp.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    superapp_storage::ensure_unified_db(&data_dir).unwrap();

    let mut initial_state = ShellState::demo();
    initial_state.store.terminal_supported = true;
    initial_state.launch_into_new_locus(PanelKey::new("terminal.session", "new"));
    let term_pid = initial_state.focused_panel_id().unwrap();
    let term_sid = match &initial_state.panels[&term_pid].state {
        superapp_core::PanelState::Terminal { session_id, .. } => session_id.clone(),
        other => panic!("expected Terminal panel, got {other:?}"),
    };

    // Agent calls terminal.list -> calls terminal.exec (asks approval) -> returns output.
    let base_url = start_mock_anthropic_server(vec![
        sse_tool_turn("tu_list", "terminal__list", "{}"),
        sse_tool_turn(
            "tu_exec",
            "terminal__exec",
            &serde_json::json!({
                "session_id": term_sid,
                "command": "echo AGENT_LIVE_EXEC_42",
                "wait_ms": 1500
            })
            .to_string(),
        ),
        sse_text_turn("Executed echo AGENT_LIVE_EXEC_42 in terminal."),
    ]);

    let creds: Arc<dyn AgentCredentialStore> =
        Arc::new(MemoryAgentCredentialStore::new(Some("sk-ant-test".into())));
    let (ag_wake_tx, ag_wake_rx) = smol::channel::bounded::<()>(1);
    let agent_engine = Arc::new(
        AgentEngine::start(
            AgentEngineConfig::for_test(data_dir, cache_dir, base_url),
            creds,
            None,
            move || {
                let _ = ag_wake_tx.try_send(());
            },
        )
        .expect("start AgentEngine"),
    );

    let deps = ShellDeps::for_test(initial_state, MailRuntimeMode::Disabled)
        .with_terminal_mode(TerminalRuntimeMode::Demo)
        .with_agent_mode(AgentRuntimeMode::Injected {
            engine: Arc::clone(&agent_engine),
            wake_rx: Some(ag_wake_rx),
        });

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_resize(size(px(1200.0), px(760.0)));
    vcx.simulate_frame();

    wait_for_terminal_output(&shell, vcx, term_pid, "Demo shell:");

    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("agent.session", "new"));
        let chat_pid = s.state().focused_panel_id().unwrap();
        assert!(
            s.state_mut()
                .edit_panel_text(chat_pid, "Run echo in terminal".into())
        );
        assert!(s.state_mut().send_agent_composer(chat_pid));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    // Wait until `terminal.exec` pauses on `AwaitingApproval` and inspect approval card fields.
    let mut approval_target: Option<(String, String, String)> = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
            s.poll_terminal_metadata_now(cx);
        });
        vcx.simulate_frame();
        approval_target = shell.read_with(vcx, |s, _| {
            let d = s.state().store.agents.chat_details.first()?;
            if d.active_status != AgentRunStatus::WaitingApproval {
                return None;
            }
            let c = d
                .turns
                .iter()
                .flat_map(|t| t.calls.iter())
                .find(|c| c.action_name == "terminal.exec" && c.status == AgentCallStatus::AwaitingApproval)?;
            assert!(
                c.input_fields
                    .iter()
                    .any(|(k, v)| k == "Command" && v == "echo AGENT_LIVE_EXEC_42"),
                "desktop approval card must show exact Command: {:?}",
                c.input_fields
            );
            Some((d.summary.id.clone(), c.run_id.clone(), c.id.clone()))
        });
        if approval_target.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (chat_id, run_id, call_id) =
        approval_target.expect("terminal.exec must pause on desktop Allow/Refuse approval card");

    // Verify command has NOT run in the live terminal before approval.
    let pre_text = shell.read_with(vcx, |s, _| {
        s.terminal_session_for_panel(term_pid)
            .unwrap()
            .read_output(50, 8192, false)
            .unwrap()
            .text
    });
    assert!(
        !pre_text.contains("AGENT_LIVE_EXEC_42"),
        "command must never execute before user approves"
    );

    // User clicks Allow!
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .resolve_agent_approval(chat_id, run_id, call_id, true);
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    // Wait for agent run to finish and verify both the live terminal screen AND tool response!
    let done_deadline = Instant::now() + Duration::from_secs(12);
    loop {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
            s.poll_terminal_metadata_now(cx);
        });
        vcx.simulate_frame();
        let done = shell.read_with(vcx, |s, _| {
            s.state()
                .store
                .agents
                .chat_details
                .first()
                .is_some_and(|d| d.active_status == AgentRunStatus::Done)
        });
        if done {
            break;
        }
        assert!(Instant::now() < done_deadline, "timed out waiting for approved terminal.exec");
        std::thread::sleep(Duration::from_millis(20));
    }

    shell.read_with(vcx, |s, _| {
        let live_out = s
            .terminal_session_for_panel(term_pid)
            .unwrap()
            .read_output(50, 8192, false)
            .unwrap()
            .text;
        assert!(
            live_out.contains("AGENT_LIVE_EXEC_42"),
            "approved command output must be visible in live Terminal panel; got: {live_out}"
        );

        let d = s.state().store.agents.chat_details.first().unwrap();
        let exec_call = d
            .turns
            .iter()
            .flat_map(|t| t.calls.iter())
            .find(|c| c.action_name == "terminal.exec")
            .unwrap();
        assert_eq!(exec_call.status, AgentCallStatus::Done);
        let preview = exec_call.output_preview.as_deref().unwrap_or("");
        assert!(
            preview.contains("AGENT_LIVE_EXEC_42"),
            "terminal.exec tool response must return command output; got: {preview}"
        );
    });
}
