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
    AgentCallStatus, AgentRunStatus, Brick, DEFAULT_AGENT_MODEL, OverlayMode, ShellState,
};
use superapp_desktop::{AgentRuntimeMode, MailRuntimeMode, ShellDeps, SuperappShell};

fn start_mock_anthropic_server(sse_turns: Vec<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock anthropic");
    let addr = listener.local_addr().unwrap();
    let idx = Arc::new(AtomicUsize::new(0));
    let turns = Arc::new(sse_turns);

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 16384];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            // Drain any remaining body bytes based on Content-Length.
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

#[gpui::test]
fn desktop_agents_ask_about_panel_paste_pill_picker_inspector_and_live_sse_core_action_e2e(
    cx: &mut TestAppContext,
) {
    // Round 1: Claude calls `panels__open` (CoreShell round-trip inside SuperappShell!).
    // Round 2: Claude responds cleanly confirming the panel was opened.
    let sse_round_1 = [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":100}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_open_1\",\"name\":\"panels__open\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"kind\\\":\\\"sql.tables\\\",\\\"arg\\\":\\\"local\\\",\\\"placement\\\":\\\"sidebar\\\",\\\"focus\\\":false}\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":22}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ]
    .concat();

    let sse_round_2 = [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m2\",\"usage\":{\"input_tokens\":140}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"## Done\\n\\nOpened **SQL Tables** in your sidebar cleanly.\\n\\n```sql\\nSELECT COUNT(*) FROM threads;\\n```\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":24}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ]
    .concat();

    let base_url = start_mock_anthropic_server(vec![sse_round_1, sse_round_2]);
    let dir = tempfile::tempdir().expect("tempdir");
    let creds = Arc::new(MemoryAgentCredentialStore::default());
    creds.set_api_key("sk-ant-test-desktop").expect("set api key");
    let cfg = AgentEngineConfig::for_test(dir.path().join("data"), dir.path().join("cache"), base_url);
    let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
    let engine = Arc::new(
        AgentEngine::start(cfg, creds, None, move || {
            let _ = wake_tx.try_send(());
        })
        .expect("start AgentEngine"),
    );

    let deps = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled).with_agent_mode(
        AgentRuntimeMode::Injected {
            engine: Arc::clone(&engine),
            wake_rx: Some(wake_rx),
        },
    );

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    vcx.simulate_frame();

    // 1. Copy Inbox context (`⌘I`) -> clipboard holds `superapp-panel: mail.inbox "primary"`
    let inbox_pid = shell.read_with(vcx, |s, _| s.state().focused_panel_id().unwrap());
    vcx.simulate_keystrokes("cmd-i");
    vcx.simulate_frame();

    // 2. Step right to preview Mail Thread and press `⇧⌘A` ("Ask About This Panel")
    vcx.simulate_keystrokes("cmd-right");
    vcx.simulate_frame();
    vcx.simulate_keystrokes("cmd-shift-a");
    vcx.simulate_frame();

    let chat_pid = shell.read_with(vcx, |s, _| s.state().focused_panel_id().unwrap());
    let (model_id, initial_pills) = shell.read_with(vcx, |s, _| {
        let view = s.state().panel_view(chat_pid).unwrap();
        let comp = view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Composer(c) => Some(c),
                _ => None,
            })
            .expect("composer brick");
        (comp.model_id.clone(), comp.pills.clone())
    });
    assert_eq!(model_id, DEFAULT_AGENT_MODEL);
    assert_eq!(initial_pills.len(), 1);
    assert_eq!(initial_pills[0].key.kind, "mail.thread");

    // 3. `⌘V` inside composer converts copied Inbox context straight into pill #2 (no raw markdown pasted!)
    vcx.simulate_keystrokes("cmd-v");
    vcx.simulate_frame();
    let (pills_after_paste, composer_text_after_paste) = shell.read_with(vcx, |s, _| {
        let view = s.state().panel_view(chat_pid).unwrap();
        let comp = view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Composer(c) => Some(c),
                _ => None,
            })
            .unwrap();
        (comp.pills.clone(), comp.text.clone())
    });
    assert_eq!(pills_after_paste.len(), 2);
    assert_eq!(pills_after_paste[1].key.kind, "mail.inbox");
    assert!(
        composer_text_after_paste.is_empty(),
        "paste-to-pill must not dump raw markdown into composer"
    );

    // 4. `⌘P` opens inline open-panel picker across ALL Loci -> filter "tables" -> Enter attaches pill #3
    vcx.simulate_keystrokes("cmd-p");
    vcx.simulate_frame();
    vcx.simulate_keystrokes("t a b l e s enter");
    vcx.simulate_frame();
    let pills_after_picker = shell.read_with(vcx, |s, _| {
        let view = s.state().panel_view(chat_pid).unwrap();
        view.document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Composer(c) => Some(c.pills.clone()),
                _ => None,
            })
            .unwrap()
    });
    assert_eq!(pills_after_picker.len(), 3);
    assert_eq!(pills_after_picker[2].key.kind, "sql.tables");

    // 5. Inspect live Inbox pill -> Context Inspector opens -> Go to Panel jumps to Inbox -> return to chat
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .inspect_live_pill_context(&pills_after_picker[1].key);
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    assert_eq!(
        shell.read_with(vcx, |s, _| s.state().overlay),
        OverlayMode::ContextInspector
    );
    shell.update(vcx, |s, cx| {
        assert!(s.state_mut().jump_to_inspected_panel());
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    assert_eq!(
        shell.read_with(vcx, |s, _| s.state().focused_panel_id()),
        Some(inbox_pid)
    );

    // Return to chat, type message, and press plain `Enter` to send to Mock Anthropic SSE!
    shell.update(vcx, |s, cx| {
        s.state_mut().focus_panel(chat_pid);
        assert!(s.state_mut().edit_panel_text(chat_pid, "Open SQL tables".into()));
        assert!(s.state_mut().send_agent_composer(chat_pid));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    // Pump async agent events until the multi-round CoreShell tool loop finishes!
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        shell.update(vcx, |s, cx| {
            s.poll_agent_runtime_now(cx);
        });
        vcx.simulate_frame();
        let done = shell.read_with(vcx, |s, _| {
            s.state().store.agents.chat_details.iter().any(|d| {
                d.active_status == AgentRunStatus::Done
                    && d.turns
                        .iter()
                        .any(|t| t.text.contains("Opened **SQL Tables** in your sidebar cleanly."))
            })
        });
        if done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for desktop AgentEngine SSE + CoreShell tool loop"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Verify frozen pills were persisted, `panels.open` tool card is Done, and `sql.tables` opened in Locus 1 sidebar!
    shell.read_with(vcx, |s, _| {
        let detail = s
            .state()
            .store
            .agents
            .chat_details
            .iter()
            .find(|d| d.active_status == AgentRunStatus::Done)
            .expect("completed chat detail");
        let user_turn = detail.turns.iter().find(|t| t.role == "user").unwrap();
        assert_eq!(user_turn.contexts.len(), 3, "all 3 pills frozen in SQLite");
        assert!(
            detail
                .turns
                .iter()
                .flat_map(|t| t.calls.iter())
                .any(|c| c.action_name == "panels.open" && c.status == AgentCallStatus::Done)
        );
        assert!(
            s.state()
                .loci[0]
                .sidebar
                .iter()
                .any(|h| h.panels.iter().any(|pid| s.state().panels[pid].key.kind == "sql.tables")),
            "Agent CoreShell `panels.open` must have opened sql.tables in Locus 1 sidebar!"
        );

        // Verify Markdown response parsed into structured RichDoc blocks (Heading, Paragraph with bold, CodeBlock)!
        let view = s.state().panel_view(chat_pid).unwrap();
        let conv = view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Conversation(c) => Some(c),
                _ => None,
            })
            .expect("conversation brick");
        let assistant_turn = conv
            .turns
            .iter()
            .rev()
            .find(|t| !t.is_user && t.rich_body.is_some())
            .expect("assistant turn must carry parsed Markdown rich_body");
        let rich = assistant_turn.rich_body.as_ref().unwrap();
        assert!(rich.blocks.iter().any(|b| matches!(b, superapp_core::DocBlock::Heading { level: 2, .. })));
        assert!(rich.blocks.iter().any(|b| matches!(b, superapp_core::DocBlock::CodeBlock { text } if text.contains("SELECT COUNT(*)"))));
    });

    // 6. Opening "New Chat" via `c` inside `agent.sessions` auto-focuses the message composer immediately!
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(superapp_core::PanelKey::new("agent.sessions", "all"));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    vcx.simulate_keystrokes("c");
    vcx.simulate_frame();
    // Typing straight away without clicking or pressing Enter must go right into the composer!
    vcx.simulate_keystrokes("h i");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        let new_pid = s.state().focused_panel_id().unwrap();
        assert_eq!(s.state().panels[&new_pid].key.kind, "agent.session");
        assert_eq!(s.state().panels[&new_pid].key.arg, "new");
        assert_eq!(
            s.state().panels[&new_pid].editor_text(),
            Some("hi"),
            "New Chat must auto-focus the message composer immediately!"
        );
    });
}

#[gpui::test]
fn desktop_system_sync_create_copy_redacted_and_two_step_join_e2e(cx: &mut TestAppContext) {
    use superapp_core::SyncConnectionState;
    use superapp_desktop::{RecordingOsHooks, SyncRuntimeMode};
    use superapp_sync::{
        InMemoryRelay, MemorySyncCredentialStore, SyncEngine, SyncEngineConfig, SyncEvent,
    };

    let relay = InMemoryRelay::new(None);

    // Start Device A SyncEngine against a temp unified DB.
    let dir_a = tempfile::tempdir().unwrap();
    let db_a = superapp_storage::ensure_unified_db(dir_a.path()).unwrap();
    superapp_agents::migrate_agents_schema_at_startup(&db_a, dir_a.path()).unwrap();
    let (ev_tx_a, ev_rx_a) = smol::channel::unbounded::<SyncEvent>();
    let mut cfg_a = SyncEngineConfig::new(db_a, "MacBook Pro", "macOS", "hw-fp-desktop-a");
    cfg_a.enable_background_ws = false;
    let eng_a = Arc::new(
        SyncEngine::start(
            cfg_a,
            Arc::new(MemorySyncCredentialStore::new()),
            Arc::new(relay.transport()),
            Arc::new(move |ev| {
                let _ = ev_tx_a.try_send(ev);
            }),
        )
        .unwrap(),
    );

    let hooks_a = RecordingOsHooks::new();
    let mut deps_a = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_sync_mode(SyncRuntimeMode::Injected {
            engine: Arc::clone(&eng_a),
            event_rx: ev_rx_a,
        });
    deps_a.os_hooks = Arc::clone(&hooks_a) as Arc<dyn superapp_desktop::OsHooks>;

    let (shell_a, vcx_a) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps_a));
    vcx_a.simulate_resize(size(px(1440.0), px(900.0)));
    vcx_a.simulate_frame();

    // Open `system.sync`, fill relay URL + secret relay token -> Create Account!
    shell_a.update(vcx_a, |s, cx| {
        s.state_mut().open_sync_panel(true);
        let pid = s.state().focused_panel_id().unwrap();
        assert!(s.set_form_field_for_test(pid, "relay_url", "https://sync.example.com".into()));
        assert!(s.set_form_field_for_test(pid, "relay_token", "super-secret-relay-tok".into()));
        s.state_mut().run_panel_action(pid, "sync.create_account");
        s.notify_state_changed_now(cx);
    });

    // Wait for SyncEngine to report configured + Synced.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        vcx_a.run_until_parked();
        vcx_a.simulate_frame();
        let ok = shell_a.read_with(vcx_a, |s, _| {
            s.state().store.sync.configured
                && s.state().store.sync.state == SyncConnectionState::Synced
        });
        if ok {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for CreateAccount");
        std::thread::sleep(Duration::from_millis(15));
    }

    // Verify ZERO plaintext secret leaked into ShellState, PanelView, or EffectLog!
    shell_a.read_with(vcx_a, |s, _| {
        let pid = s.state().focused_panel_id().unwrap();
        let view_dbg = format!("{:?}", s.state().panel_view(pid));
        assert!(!view_dbg.contains("super-secret-relay-tok"));
        for rec in s.state().effects.records() {
            assert!(!rec.effect.payload_text().contains("super-secret-relay-tok"));
            assert!(!format!("{:?}", rec.effect).contains("super-secret-relay-tok"));
        }
    });

    // Trigger `sync.copy_token` -> copies via `copy_sensitive_local_only` with zero token in EffectLog!
    shell_a.update(vcx_a, |s, cx| {
        let pid = s.state().focused_panel_id().unwrap();
        s.state_mut().run_panel_action(pid, "sync.copy_token");
        s.notify_state_changed_now(cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        vcx_a.run_until_parked();
        vcx_a.simulate_frame();
        if !hooks_a.sensitive_copy_digests.lock().unwrap().is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for sensitive token copy");
        std::thread::sleep(Duration::from_millis(15));
    }
    let exported_token = eng_a.export_pairing_token_blocking().unwrap();
    let expected_digest =
        superapp_storage::sync_meta::sha256_bytes(exported_token.as_bytes()).to_vec();
    assert_eq!(
        hooks_a.sensitive_copy_digests.lock().unwrap()[0],
        expected_digest,
        "Copy Pairing Token must invoke hardened sensitive clipboard with exact token digest"
    );

    // Mount Device B -> two-step Preview Join -> Confirm Join (Download Only)!
    let dir_b = tempfile::tempdir().unwrap();
    let db_b = superapp_storage::ensure_unified_db(dir_b.path()).unwrap();
    superapp_agents::migrate_agents_schema_at_startup(&db_b, dir_b.path()).unwrap();
    let (ev_tx_b, ev_rx_b) = smol::channel::unbounded::<SyncEvent>();
    let mut cfg_b = SyncEngineConfig::new(db_b, "Mac Studio", "macOS", "hw-fp-desktop-b");
    cfg_b.enable_background_ws = false;
    let eng_b = Arc::new(
        SyncEngine::start(
            cfg_b,
            Arc::new(MemorySyncCredentialStore::new()),
            Arc::new(relay.transport()),
            Arc::new(move |ev| {
                let _ = ev_tx_b.try_send(ev);
            }),
        )
        .unwrap(),
    );
    let deps_b = ShellDeps::for_test(ShellState::demo(), MailRuntimeMode::Disabled)
        .with_sync_mode(SyncRuntimeMode::Injected {
            engine: Arc::clone(&eng_b),
            event_rx: ev_rx_b,
        });
    let (shell_b, vcx_b) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps_b));
    vcx_b.simulate_resize(size(px(1440.0), px(900.0)));
    vcx_b.simulate_frame();

    shell_b.update(vcx_b, |s, cx| {
        s.state_mut().open_sync_panel(true);
        let pid = s.state().focused_panel_id().unwrap();
        assert!(s.set_form_field_for_test(pid, "pairing_token", exported_token.to_string()));
        s.state_mut().run_panel_action(pid, "sync.preview_join");
        s.notify_state_changed_now(cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        vcx_b.run_until_parked();
        vcx_b.simulate_frame();
        if shell_b.read_with(vcx_b, |s, _| s.state().store.sync.join_preview.is_some()) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for JoinPreviewReady");
        std::thread::sleep(Duration::from_millis(15));
    }

    // Confirm Download Only -> Device B transitions cleanly to configured + Synced!
    shell_b.update(vcx_b, |s, cx| {
        let pid = s.state().focused_panel_id().unwrap();
        s.state_mut()
            .run_panel_action(pid, "sync.confirm_join_download_only");
        s.notify_state_changed_now(cx);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        vcx_b.run_until_parked();
        vcx_b.simulate_frame();
        let ok = shell_b.read_with(vcx_b, |s, _| {
            s.state().store.sync.configured
                && s.state().store.sync.state == SyncConnectionState::Synced
                && s.state().store.sync.join_preview.is_none()
        });
        if ok {
            break;
        }
        if Instant::now() >= deadline {
            let dbg = shell_b.read_with(vcx_b, |s, _| {
                format!("sync={:?}\neffects={:?}", s.state().store.sync, s.state().effects.records())
            });
            panic!("timed out waiting for ConfirmJoin:\n{dbg}");
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    // Verify ZERO pairing token bytes leaked anywhere in Device B's EffectLog or PanelView!
    shell_b.read_with(vcx_b, |s, _| {
        let tok_str = exported_token.as_str();
        for rec in s.state().effects.records() {
            assert!(!rec.effect.payload_text().contains(tok_str));
            assert!(!format!("{:?}", rec.effect).contains(tok_str));
        }
    });
}

#[gpui::test]
fn agent_chat_autoscrolls_at_bottom_disengages_on_scroll_up_and_resumes_at_bottom(
    cx: &mut TestAppContext,
) {
    use gpui::{Modifiers, ScrollDelta, ScrollWheelEvent, TouchPhase, VisualContext, point, px, size};
    use superapp_core::{
        AgentChatDetail, AgentChatSummary, AgentHydration, AgentStreamTail, AgentTurnRecord,
        PanelKey,
    };

    let chat_id = "019a0000-0000-7000-8000-000000000701";
    let make_hydration = |turns: Vec<AgentTurnRecord>, status: AgentRunStatus| {
        let summary = AgentChatSummary {
            id: chat_id.into(),
            title: "Autoscroll Test Chat".into(),
            model: "claude-opus-5-5".into(),
            status,
            last_preview: "Streaming test".into(),
            updated_ms: 1_700_000_000_000,
            updated_label: "now".into(),
            turn_count: turns.len(),
            awaiting_approval: false,
            last_error: None,
            sync_excluded: false,
            active_origin_label: None,
            panel_origin_slug: None,
            panel_origin_id: None,
        };
        AgentHydration {
            chats: vec![summary.clone()],
            chat_details: vec![AgentChatDetail {
                summary,
                active_run_id: Some("run-1".into()),
                active_status: status,
                active_stop_reason: None,
                active_error: None,
                turns,
                stream_tail: None,
                active_run_is_remote: false,
                active_origin_device_name: None,
                sync_excluded: false,
                remote_cancel_requested: false,
            }],
            api_key_configured: true,
            api_key_source: "test".into(),
            default_model: "claude-opus-5-5".into(),
            settings_status: None,
            local_device_id: String::new(),
            panel_approvals: Vec::new(),
        }
    };

    let mut state = ShellState::demo();
    state.apply_agent_hydration(make_hydration(
        vec![AgentTurnRecord {
            id: "turn-1".into(),
            run_id: Some("run-1".into()),
            seq: 1,
            role: "user".into(),
            text: "Write a long report with many sections.".into(),
            thinking: None,
            contexts: Vec::new(),
            server_searches: Vec::new(),
            calls: Vec::new(),
            usage_label: None,
            stop_reason: None,
            created_label: "12:00".into(),
        }],
        AgentRunStatus::Streaming,
    ));
    state.launch_into_new_locus(PanelKey::new("agent.session", format!("chat:{chat_id}")));
    let chat_pid = state.focused_panel_id().expect("agent chat focused");

    let deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    let win = vcx.window_handle();
    vcx.simulate_window_resize(win, size(px(1200.0), px(520.0)));
    vcx.simulate_frame();

    // Initially short (1 turn fits inside viewport, max_h == 0 -> at bottom).
    let (y0, max0) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(y0.abs() < 1.0 && max0 < 1.0, "expected short chat to fit initially: y0={y0}, max0={max0}");

    // 1. Stream multiple chunks growing far beyond viewport -> must stay pinned at bottom!
    let mut streamed = String::new();
    for chunk in 1..=28 {
        streamed.push_str(&format!(
            "Paragraph {chunk:02}: deterministic streaming text line verifying live bottom-anchored autoscroll.\n\n"
        ));
        shell.update(vcx, |s, cx| {
            s.state_mut().apply_agent_stream_delta(
                chat_id,
                AgentStreamTail {
                    run_id: "run-1".into(),
                    thinking: String::new(),
                    text: streamed.clone(),
                    server_searches: Vec::new(),
                },
            );
            s.notify_state_changed_now(cx);
        });
        vcx.simulate_frame();
    }
    let (y_stream, max_stream) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        max_stream > 250.0,
        "streamed chat must overflow viewport: max={max_stream}"
    );
    assert!(
        (y_stream + max_stream).abs() < 2.0,
        "streaming while at bottom MUST autoscroll to -max ({max_stream}), got {y_stream}"
    );

    // 2. Typing a multi-line prompt in the composer while at bottom keeps chat anchored at bottom!
    shell.update(vcx, |s, cx| {
        s.state_mut()
            .edit_panel_text(chat_pid, "Line 1\nLine 2\nLine 3\nLine 4".into());
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    let (y_comp, max_comp) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        max_comp > max_stream + 10.0,
        "multiline composer must grow and increase max scroll ({max_stream} -> {max_comp})"
    );
    assert!(
        (y_comp + max_comp).abs() < 2.0,
        "composer growth while at bottom must keep chat pinned at bottom (max={max_comp}, y={y_comp})"
    );

    // 3. Even a small upward trackpad scroll (10px) disengages autoscroll immediately!
    vcx.simulate_event(ScrollWheelEvent {
        position: point(px(300.0), px(220.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(10.0))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
    });
    vcx.simulate_frame();
    let (y_up_small, max_before_more) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        y_up_small > -max_before_more + 5.0,
        "upward wheel scroll must move away from bottom: y={y_up_small}, max={max_before_more}"
    );

    // Stream 6 more paragraphs -> scroll offset MUST NOT jump back to bottom!
    for chunk in 29..=34 {
        streamed.push_str(&format!(
            "Paragraph {chunk:02}: additional streaming output while user is scrolled up reading earlier turns.\n\n"
        ));
        shell.update(vcx, |s, cx| {
            s.state_mut().apply_agent_stream_delta(
                chat_id,
                AgentStreamTail {
                    run_id: "run-1".into(),
                    thinking: String::new(),
                    text: streamed.clone(),
                    server_searches: Vec::new(),
                },
            );
            s.notify_state_changed_now(cx);
        });
        vcx.simulate_frame();
    }
    let (y_after_up_stream, max_after_up_stream) =
        shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        max_after_up_stream > max_before_more + 60.0,
        "new chunks must grow content further ({max_before_more} -> {max_after_up_stream})"
    );
    assert!(
        (y_after_up_stream - y_up_small).abs() < 1.5,
        "autoscroll MUST stay disengaged when user scrolled up! expected ~{y_up_small}, got {y_after_up_stream} (max={max_after_up_stream})"
    );

    // 4. Scroll back down to bottom (`End`) -> subsequent streaming RESUMES autoscrolling!
    vcx.simulate_keystrokes("escape");
    vcx.simulate_frame();
    vcx.simulate_keystrokes("end");
    vcx.simulate_frame();
    let (y_reattached, max_reattached) =
        shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        (y_reattached + max_reattached).abs() < 2.0,
        "End must scroll to bottom: y={y_reattached}, max={max_reattached}"
    );

    for chunk in 35..=40 {
        streamed.push_str(&format!(
            "Paragraph {chunk:02}: resumed autoscroll chunk after user returned to the bottom.\n\n"
        ));
        shell.update(vcx, |s, cx| {
            s.state_mut().apply_agent_stream_delta(
                chat_id,
                AgentStreamTail {
                    run_id: "run-1".into(),
                    thinking: String::new(),
                    text: streamed.clone(),
                    server_searches: Vec::new(),
                },
            );
            s.notify_state_changed_now(cx);
        });
        vcx.simulate_frame();
    }
    let (y_resumed, max_resumed) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        max_resumed > max_reattached + 60.0,
        "resumed chunks must grow content ({max_reattached} -> {max_resumed})"
    );
    assert!(
        (y_resumed + max_resumed).abs() < 2.0,
        "autoscroll MUST resume once back at bottom: expected -{}, got {}",
        max_resumed,
        y_resumed
    );

    // 5. Final hydration with a collapsible Thinking block autoscrolls to bottom;
    //    then toggling the Thinking drawer open MUST NOT yank the viewport!
    let long_thinking = (1..=18)
        .map(|i| format!("Reasoning line {i:02} explaining intermediate analysis steps."))
        .collect::<Vec<_>>()
        .join("\n");
    shell.update(vcx, |s, cx| {
        s.state_mut().apply_agent_hydration(make_hydration(
            vec![
                AgentTurnRecord {
                    id: "turn-1".into(),
                    run_id: Some("run-1".into()),
                    seq: 1,
                    role: "user".into(),
                    text: "Write a long report with many sections.".into(),
                    thinking: None,
                    contexts: Vec::new(),
                    server_searches: Vec::new(),
                    calls: Vec::new(),
                    usage_label: None,
                    stop_reason: None,
                    created_label: "12:00".into(),
                },
                AgentTurnRecord {
                    id: "turn-2".into(),
                    run_id: Some("run-1".into()),
                    seq: 2,
                    role: "assistant".into(),
                    text: streamed.clone(),
                    thinking: Some(long_thinking),
                    contexts: Vec::new(),
                    server_searches: Vec::new(),
                    calls: Vec::new(),
                    usage_label: Some("1.2k in · 840 out".into()),
                    stop_reason: Some("end_turn".into()),
                    created_label: "12:01".into(),
                },
            ],
            AgentRunStatus::Done,
        ));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    let (y_done, max_done) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        (y_done + max_done).abs() < 2.0,
        "final hydrated assistant turn must stay pinned at bottom (max={max_done}, y={y_done})"
    );

    // Expand thinking drawer -> max_h grows, but viewport offset must stay put (not jump down)!
    shell.update(vcx, |s, cx| {
        s.state_mut().toggle_agent_thinking(chat_pid, "turn-2");
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    let (y_after_toggle, max_after_toggle) =
        shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        max_after_toggle > max_done + 80.0,
        "expanding thinking drawer must increase content height ({max_done} -> {max_after_toggle})"
    );
    assert!(
        (y_after_toggle - y_done).abs() < 1.5,
        "expanding a thinking drawer must NOT yank scroll to bottom (before={y_done}, after={y_after_toggle}, max={max_after_toggle})"
    );

    // 6. Fullscreen mode: scroll to bottom, stream another turn -> autoscrolls cleanly in Fullscreen too!
    vcx.simulate_keystrokes("end");
    vcx.simulate_frame();
    shell.update(vcx, |s, cx| {
        s.state_mut().toggle_fullscreen();
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    let (_, max_fs_before) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    for chunk in 41..=52 {
        streamed.push_str(&format!(
            "Fullscreen paragraph {chunk:02}: verifying bottom autoscroll in maximized fullscreen mode.\n\n"
        ));
        shell.update(vcx, |s, cx| {
            s.state_mut().apply_agent_stream_delta(
                chat_id,
                AgentStreamTail {
                    run_id: "run-2".into(),
                    thinking: String::new(),
                    text: streamed.clone(),
                    server_searches: Vec::new(),
                },
            );
            s.notify_state_changed_now(cx);
        });
        vcx.simulate_frame();
    }
    let (y_fs, max_fs) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        max_fs > max_fs_before + 40.0,
        "fullscreen stream must grow content ({max_fs_before} -> {max_fs})"
    );
    assert!(
        (y_fs + max_fs).abs() < 2.0,
        "fullscreen mode must also autoscroll while at bottom (max={max_fs}, y={y_fs})"
    );

    // 7. Sidebar mode: open the live agent chat inside the right 1/3 Sidebar -> streaming
    //    autoscrolls cleanly there too!
    shell.update(vcx, |s, cx| {
        s.state_mut().toggle_fullscreen();
        let lid = s.state().current_locus().id;
        s.state_mut()
            .relocate_panel(chat_pid, superapp_core::DropDestination::LocusSidebar(lid));
        s.state_mut().focus_sidebar();
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    vcx.simulate_keystrokes("end");
    vcx.simulate_frame();
    let (_, max_sb_before) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    for chunk in 53..=60 {
        streamed.push_str(&format!(
            "Sidebar paragraph {chunk:02}: verifying bottom autoscroll inside the right sidebar.\n\n"
        ));
        shell.update(vcx, |s, cx| {
            s.state_mut().apply_agent_stream_delta(
                chat_id,
                AgentStreamTail {
                    run_id: "run-2".into(),
                    thinking: String::new(),
                    text: streamed.clone(),
                    server_searches: Vec::new(),
                },
            );
            s.notify_state_changed_now(cx);
        });
        vcx.simulate_frame();
    }
    let (y_sb, max_sb) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        max_sb > max_sb_before + 60.0,
        "sidebar stream must grow content ({max_sb_before} -> {max_sb})"
    );
    assert!(
        (y_sb + max_sb).abs() < 2.0,
        "sidebar agent chat must also autoscroll while at bottom (max={max_sb}, y={y_sb})"
    );
}

#[gpui::test]
fn desktop_agent_settings_saves_api_key_and_hydrates_configured_status(cx: &mut TestAppContext) {
    use superapp_agents::AgentCredentialStore;
    use superapp_core::PanelKey;

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let cache_dir = tmp.path().join("cache");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let db_path = superapp_storage::ensure_unified_db(&data_dir).unwrap();
    superapp_agents::migrate_agents_schema_at_startup(&db_path, &data_dir).unwrap();

    let creds = Arc::new(MemoryAgentCredentialStore::new(None));
    let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
    let cfg = AgentEngineConfig::for_test(data_dir, cache_dir, "http://127.0.0.1:9".into());
    let engine = Arc::new(
        AgentEngine::start(
            cfg,
            Arc::clone(&creds) as Arc<dyn AgentCredentialStore>,
            None,
            move || {
                let _ = wake_tx.try_send(());
            },
        )
        .expect("start AgentEngine on v3 unified DB"),
    );

    let mut state = ShellState::demo();
    state.launch_into_new_locus(PanelKey::new("agent.settings", "anthropic"));
    let settings_pid = state.focused_panel_id().unwrap();

    let deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled).with_agent_mode(
        AgentRuntimeMode::Injected {
            engine: Arc::clone(&engine),
            wake_rx: Some(wake_rx),
        },
    );
    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.simulate_resize(size(px(1200.0), px(760.0)));
    vcx.run_until_parked();
    vcx.simulate_frame();

    shell.update(vcx, |s, cx| {
        assert!(s.set_form_field_for_test(
            settings_pid,
            "api_key",
            "sk-ant-api03-test-key-12345".into()
        ));
        s.state_mut()
            .run_panel_action(settings_pid, "agent_settings.save");
        s.notify_state_changed_now(cx);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        vcx.run_until_parked();
        vcx.simulate_frame();
        let saved = shell.read_with(vcx, |s, _| {
            s.state().store.agents.api_key_configured
                && s.state().store.agents.settings_status.as_deref() == Some("Settings saved")
        });
        if saved {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for AgentSaveSettings to save and hydrate"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(
        creds.get_api_key().map(|(k, _)| k).as_deref(),
        Some("sk-ant-api03-test-key-12345")
    );
}

#[gpui::test]
fn agent_chat_links_switch_platform_cursor_to_pointing_hand_across_markdown_and_scroll(
    cx: &mut TestAppContext,
) {
    use gpui::{CursorStyle, Modifiers, MouseButton, point, px, size};
    use superapp_core::{
        AgentChatDetail, AgentChatSummary, AgentHydration, AgentStreamTail, AgentTurnRecord,
        PanelKey,
    };
    use superapp_desktop::DesktopTestProbe;

    let chat_id = "019a0000-0000-7000-8000-000000000999";
    let markdown = "\
# [Heading Panel](superapp://panel/mail.inbox)

Plain intro before [Inbox Panel](superapp://panel/mail.inbox) and [External Site](https://example.com/ext) plus bare https://example.com/bare, Docs:https://example.com/colon-http, Link:superapp://panel/mail.accounts, and Superapp://panel/agent.sessions right here.

Plain linkless paragraph sitting cleanly between two link paragraphs for drag selection recovery checks.

Привет мир — **жирный текст** и [`threads`](superapp://panel/sql.query/threads) рядом с [**Bold** Mixed Link](superapp://panel/custom.panels) и 📧 [Emoji Link](https://example.com/emoji-link).

Line one of soft-wrapped paragraph
and line two has [Second Line Link](https://example.com/line2) after newline.

Check this very long link that wraps across multiple visual lines inside the chat column: [Very Long Wrapped Agent Link Label That Definitely Exceeds A Single Line Width Inside The Chat Panel](https://example.com/wrapped-agent) right at the end.

- Bullet item with [List Link](https://example.com/list-link) inside
- Second bullet item without links

> Quoted paragraph with [Quote Link](https://example.com/quote-link) inside

| Item | Link |
| --- | --- |
| Row 1 | [Table Link](https://example.com/table-link) |";

    let summary = AgentChatSummary {
        id: chat_id.into(),
        title: "Cursor Link Test".into(),
        model: "claude-opus-5-5".into(),
        status: AgentRunStatus::Done,
        last_preview: "Links test".into(),
        updated_ms: 1_700_000_000_000,
        updated_label: "now".into(),
        turn_count: 2,
        awaiting_approval: false,
        last_error: None,
        sync_excluded: false,
        active_origin_label: None,
        panel_origin_slug: None,
        panel_origin_id: None,
    };
    let hydration = AgentHydration {
        chats: vec![summary.clone()],
        chat_details: vec![AgentChatDetail {
            summary,
            active_run_id: Some("run-links".into()),
            active_status: AgentRunStatus::Done,
            active_stop_reason: None,
            active_error: None,
            turns: vec![
                AgentTurnRecord {
                    id: "t1".into(),
                    run_id: Some("run-links".into()),
                    seq: 1,
                    role: "user".into(),
                    text: "Check plain user message text for drag selection without links".into(),
                    thinking: None,
                    contexts: Vec::new(),
                    server_searches: Vec::new(),
                    calls: Vec::new(),
                    usage_label: None,
                    stop_reason: None,
                    created_label: "12:00".into(),
                },
                AgentTurnRecord {
                    id: "t2".into(),
                    run_id: Some("run-links".into()),
                    seq: 2,
                    role: "assistant".into(),
                    text: markdown.into(),
                    thinking: None,
                    contexts: Vec::new(),
                    server_searches: Vec::new(),
                    calls: Vec::new(),
                    usage_label: None,
                    stop_reason: Some("end_turn".into()),
                    created_label: "12:00".into(),
                },
            ],
            stream_tail: Some(AgentStreamTail {
                run_id: "run-stream".into(),
                thinking: String::new(),
                text: "Streaming [Live Link](https://example.com/stream-link) now.".into(),
                server_searches: Vec::new(),
            }),
            active_run_is_remote: false,
            active_origin_device_name: None,
            sync_excluded: false,
            remote_cancel_requested: false,
        }],
        api_key_configured: true,
        api_key_source: "test".into(),
        default_model: "claude-opus-5-5".into(),
        settings_status: None,
        local_device_id: String::new(),
        panel_approvals: Vec::new(),
    };

    let mut state = ShellState::demo();
    state.apply_agent_hydration(hydration);
    state.launch_into_new_locus(PanelKey::new("agent.session", format!("chat:{chat_id}")));
    let chat_pid = state.focused_panel_id().unwrap();

    let probe = DesktopTestProbe::new();
    cx.set_global(probe.clone());
    let deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_resize(size(px(1200.0), px(900.0)));
    vcx.simulate_frame();

    let snap = probe.snapshot();
    // Mixed bold+plain link `[**Bold** Mixed Link](superapp://panel/custom.panels)` must coalesce
    // into a single seamless hitbox per visual line (zero split seam between styled sub-spans).
    let mixed_segs: Vec<_> = snap
        .selectable_links
        .iter()
        .filter(|l| l.href == "superapp://panel/custom.panels")
        .collect();
    assert_eq!(
        mixed_segs.len(),
        1,
        "adjacent styled spans sharing the same href on one line must coalesce into 1 hitbox"
    );

    for expected_href in [
        "superapp://panel/mail.inbox",
        "https://example.com/ext",
        "https://example.com/bare",
        "https://example.com/colon-http",
        "superapp://panel/mail.accounts",
        "Superapp://panel/agent.sessions",
        "superapp://panel/sql.query/threads",
        "superapp://panel/custom.panels",
        "https://example.com/emoji-link",
        "https://example.com/line2",
        "https://example.com/wrapped-agent",
        "https://example.com/list-link",
        "https://example.com/quote-link",
        "https://example.com/table-link",
        "https://example.com/stream-link",
    ] {
        let segs: Vec<_> = snap
            .selectable_links
            .iter()
            .filter(|l| l.href == expected_href)
            .collect();
        assert!(
            !segs.is_empty(),
            "missing hitbox segment for {expected_href}; all={:?}",
            snap.selectable_links
                .iter()
                .map(|l| (&l.href, l.bounds))
                .collect::<Vec<_>>()
        );
        for seg in &segs {
            let visible = seg.bounds.intersect(&seg.clip_bounds);
            assert!(
                f32::from(visible.size.width) > 2.0 && f32::from(visible.size.height) > 2.0,
                "link segment for {expected_href} is clipped/empty: bounds={:?} clip={:?}",
                seg.bounds,
                seg.clip_bounds
            );
            vcx.simulate_mouse_move(visible.center(), None, Modifiers::none());
            assert_eq!(
                vcx.active_cursor_style(),
                CursorStyle::PointingHand,
                "hovering {expected_href} at {:?} must set PointingHand cursor",
                visible.center()
            );
        }
    }

    // Visual geometry check: double-clicking at the center of the link after Cyrillic + bold +
    // inline code + 4-byte emoji must select a word inside `"Emoji Link"` (proving hitbox rects
    // align pixel-for-pixel with MacTextSystem/CoreText glyph positions).
    let emoji_seg = snap
        .selectable_links
        .iter()
        .find(|l| l.href == "https://example.com/emoji-link")
        .unwrap();
    vcx.simulate_event(gpui::MouseDownEvent {
        position: emoji_seg.bounds.center(),
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    vcx.simulate_keystrokes("cmd-c");
    vcx.simulate_frame();
    let copied_emoji_word = shell.read_with(vcx, |s, _| {
        s.state()
            .effects
            .records()
            .iter()
            .rev()
            .find_map(|r| match &r.effect {
                superapp_core::Effect::CopyToClipboard { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    });
    assert!(
        copied_emoji_word == "Emoji" || copied_emoji_word == "Link",
        "Emoji Link hitbox center must align with actual rendered glyphs; double-click copied {copied_emoji_word:?}"
    );

    // Moving to plain text beside an inline link must restore IBeam!
    let ext_seg = snap
        .selectable_links
        .iter()
        .find(|l| l.href == "https://example.com/ext")
        .unwrap();
    let beside = point(ext_seg.bounds.origin.x - px(10.0), ext_seg.bounds.center().y);
    vcx.simulate_mouse_move(beside, None, Modifiers::none());
    assert_eq!(
        vcx.active_cursor_style(),
        CursorStyle::IBeam,
        "hovering plain text beside link must show IBeam"
    );

    // Drag-selecting across a link suppresses PointingHand and restores it on MouseUp
    // via a REAL dirty-gated frame tick (`simulate_frame_if_dirty`).
    vcx.simulate_mouse_down(
        point(ext_seg.bounds.origin.x + px(2.0), ext_seg.bounds.center().y),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(ext_seg.bounds.right() - px(2.0), ext_seg.bounds.center().y),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_frame_if_dirty();
    assert_eq!(vcx.active_cursor_style(), CursorStyle::IBeam);
    vcx.simulate_mouse_up(
        point(ext_seg.bounds.right() - px(2.0), ext_seg.bounds.center().y),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_frame_if_dirty();
    assert_eq!(vcx.active_cursor_style(), CursorStyle::PointingHand);

    // Regression 1: drag-selecting inside a LINKLESS text block (positioned cleanly between the
    // intro paragraph and the Cyrillic paragraph) and releasing MouseUp MUST mark the window dirty
    // so a normal vsync tick restores PointingHand on links in ALL other blocks!
    let intro_bottom = snap
        .selectable_links
        .iter()
        .filter(|l| l.href == "Superapp://panel/agent.sessions")
        .map(|l| f32::from(l.bounds.bottom()))
        .fold(f32::NEG_INFINITY, f32::max);
    let cyrillic_top = snap
        .selectable_links
        .iter()
        .filter(|l| l.href == "superapp://panel/sql.query/threads")
        .map(|l| f32::from(l.bounds.top()))
        .fold(f32::INFINITY, f32::min);
    let linkless_y = (intro_bottom + cyrillic_top) * 0.5;
    let linkless_x = f32::from(ext_seg.bounds.origin.x);
    vcx.simulate_mouse_move(
        point(px(linkless_x), px(linkless_y)),
        None,
        Modifiers::none(),
    );
    assert_eq!(
        vcx.active_cursor_style(),
        CursorStyle::IBeam,
        "midpoint between intro and Cyrillic paragraphs must land on the linkless paragraph"
    );
    vcx.simulate_mouse_down(
        point(px(linkless_x), px(linkless_y)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(linkless_x + 48.0), px(linkless_y)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_frame_if_dirty();
    assert!(
        probe.snapshot().selectable_links.iter().all(|l| !l.pointer_cursor),
        "dragging in linkless block suppresses PointingHand across blocks"
    );
    vcx.simulate_mouse_up(
        point(px(linkless_x + 48.0), px(linkless_y)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_frame_if_dirty();
    vcx.simulate_mouse_move(ext_seg.bounds.center(), None, Modifiers::none());
    assert_eq!(
        vcx.active_cursor_style(),
        CursorStyle::PointingHand,
        "hovering a link after drag-selecting in a linkless block must restore PointingHand on the next dirty tick"
    );

    // Regression 2a: macOS Ctrl+Left-Up remaps MouseUp to MouseButton::Right; ending a drag via
    // MouseButton::Right must clear `dragging` and immediately restore PointingHand!
    vcx.simulate_mouse_down(
        point(px(linkless_x), px(linkless_y)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(linkless_x + 44.0), px(linkless_y)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_frame_if_dirty();
    vcx.simulate_mouse_up(
        point(px(linkless_x + 44.0), px(linkless_y)),
        MouseButton::Right,
        Modifiers::none(),
    );
    vcx.simulate_frame_if_dirty();
    vcx.simulate_mouse_move(ext_seg.bounds.center(), None, Modifiers::none());
    assert_eq!(
        vcx.active_cursor_style(),
        CursorStyle::PointingHand,
        "Ctrl+Left-Up (remapped to Right) must end drag and restore PointingHand immediately"
    );

    // Regression 2b: if a drag ends without a MouseUp delivered (e.g. active block unmounted mid-drag)
    // and the pointer moves with no button pressed, stale dragging state must clear and restore PointingHand!
    vcx.simulate_mouse_down(
        point(px(linkless_x), px(linkless_y)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(linkless_x + 40.0), px(linkless_y)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_frame_if_dirty();
    vcx.simulate_mouse_move(ext_seg.bounds.center(), None, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    assert_eq!(
        vcx.active_cursor_style(),
        CursorStyle::PointingHand,
        "missed MouseUp followed by unpressed MouseMove must restore PointingHand"
    );

    // Regression 3: clicking a panel link opens the child panel; while the Agents chat is
    // now UNFOCUSED on the left, hovering another panel link shows PointingHand AND clicking
    // it with an intervening frame between MouseDown and MouseUp activates on the FIRST click!
    let sql_seg = probe
        .snapshot()
        .selectable_links
        .into_iter()
        .find(|l| l.href == "superapp://panel/sql.query/threads")
        .unwrap();
    vcx.simulate_click(sql_seg.bounds.center(), Modifiers::none());
    vcx.simulate_frame();
    let focused_after_first = shell.read_with(vcx, |s, _| s.state().focused_panel_id().unwrap());
    assert_ne!(
        focused_after_first, chat_pid,
        "clicking superapp://panel/sql.query/threads must open & focus child panel"
    );
    let custom_seg = probe
        .snapshot()
        .selectable_links
        .into_iter()
        .find(|l| l.href == "superapp://panel/custom.panels")
        .unwrap();
    let custom_vis = custom_seg.bounds.intersect(&custom_seg.clip_bounds);
    let custom_pt = custom_vis.center();
    vcx.simulate_mouse_move(custom_pt, None, Modifiers::none());
    assert_eq!(
        vcx.active_cursor_style(),
        CursorStyle::PointingHand,
        "hovering link in unfocused Agents chat must still show PointingHand"
    );
    vcx.simulate_mouse_down(custom_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    vcx.simulate_mouse_up(custom_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame();
    let focused_kind = shell.read_with(vcx, |s, _| {
        let fid = s.state().focused_panel_id().unwrap();
        s.state().panels.get(&fid).unwrap().key.kind.clone()
    });
    assert_eq!(
        focused_kind, "custom.panels",
        "clicking a link in an unfocused Agents chat (with intervening frame) must navigate on the first click"
    );

    // Regression 4: Scrolled Agents chat (short viewport -> overflows & scrolls), Fullscreen,
    // and Sidebar all register accurate PointingHand hitboxes clipped to the scroll viewport!
    shell.update(vcx, |s, cx| {
        s.state_mut().focus_panel(chat_pid);
        s.state_mut().toggle_fullscreen();
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_resize(size(px(900.0), px(420.0)));
    vcx.simulate_frame();
    // Scroll down to bottom so top heading link is clipped off above the pinned header and
    // bottom stream link is visible inside the scrolled viewport.
    vcx.simulate_keystrokes("escape");
    vcx.simulate_frame();
    vcx.simulate_keystrokes("end");
    vcx.simulate_frame();
    let (scroll_y, max_scroll) = shell.read_with(vcx, |s, _| s.panel_scroll_offset(chat_pid));
    assert!(
        max_scroll > 50.0 && scroll_y < -40.0,
        "short fullscreen Agents chat must scroll down (y={scroll_y}, max={max_scroll})"
    );
    let scrolled_snap = probe.snapshot();
    let stream_seg = scrolled_snap
        .selectable_links
        .iter()
        .find(|l| l.href == "https://example.com/stream-link")
        .unwrap();
    let stream_vis = stream_seg.bounds.intersect(&stream_seg.clip_bounds);
    assert!(
        f32::from(stream_vis.size.width) > 4.0 && f32::from(stream_vis.size.height) > 4.0,
        "bottom link in scrolled chat must be visible: {stream_seg:?}"
    );
    vcx.simulate_mouse_move(stream_vis.center(), None, Modifiers::none());
    assert_eq!(
        vcx.active_cursor_style(),
        CursorStyle::PointingHand,
        "hovering link inside scrolled fullscreen Agents chat must show PointingHand"
    );
    // Scrolled-off heading link must NOT steal PointingHand over the pinned header.
    let heading_seg = scrolled_snap
        .selectable_links
        .iter()
        .find(|l| l.href == "superapp://panel/mail.inbox")
        .unwrap();
    assert!(
        f32::from(heading_seg.bounds.bottom()) <= f32::from(heading_seg.clip_bounds.top()) + 1.0,
        "heading link should be scrolled above clip viewport: {heading_seg:?}"
    );
    let hdr = scrolled_snap
        .header_bounds
        .get(&chat_pid)
        .expect("scrolled Agents chat must record pinned header bounds");
    vcx.simulate_mouse_move(hdr.center(), None, Modifiers::none());
    assert_ne!(
        vcx.active_cursor_style(),
        CursorStyle::PointingHand,
        "scrolled-off link behind pinned header must not show PointingHand"
    );

    // Relocate Agents chat into right 1/3 Sidebar -> links there also show PointingHand!
    shell.update(vcx, |s, cx| {
        s.state_mut().toggle_fullscreen();
        let lid = s.state().current_locus().id;
        s.state_mut()
            .relocate_panel(chat_pid, superapp_core::DropDestination::LocusSidebar(lid));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_resize(size(px(1200.0), px(900.0)));
    vcx.simulate_frame();
    let sb_snap = probe.snapshot();
    let sb_link = sb_snap
        .selectable_links
        .iter()
        .find(|l| l.href == "https://example.com/list-link")
        .unwrap();
    let sb_vis = sb_link.bounds.intersect(&sb_link.clip_bounds);
    assert!(
        f32::from(sb_vis.size.width) > 4.0 && f32::from(sb_vis.size.height) > 4.0,
        "sidebar link must be visible: {sb_link:?}"
    );
    vcx.simulate_mouse_move(sb_vis.center(), None, Modifiers::none());
    assert_eq!(
        vcx.active_cursor_style(),
        CursorStyle::PointingHand,
        "hovering link in Sidebar Agents chat must show PointingHand"
    );
}

#[gpui::test]
fn agent_chat_links_handle_rtl_unfocused_drag_and_streaming_shift(cx: &mut TestAppContext) {
    use gpui::{CursorStyle, Modifiers, MouseButton, point, px, size};
    use std::sync::Arc;
    use superapp_core::{
        AgentChatDetail, AgentChatSummary, AgentHydration, AgentStreamTail, AgentTurnRecord,
        PanelKey,
    };
    use superapp_desktop::{DesktopTestProbe, RecordingOsHooks};

    let chat_id = "019a0000-0000-7000-8000-000000000998";
    let markdown = "\
אבג [קישור](https://example.com/rtl-hebrew) דהו

שלום [Open](https://example.com/rtl-latin) עולם

Check this wide prefix text so the link stays comfortably visible on the right half when scrolled [External Link](https://example.com/ext-unfocused) and trailing prose words here.";

    let summary = AgentChatSummary {
        id: chat_id.into(),
        title: "RTL & Focus Link Test".into(),
        model: "claude-opus-5-5".into(),
        status: AgentRunStatus::Done,
        last_preview: "RTL test".into(),
        updated_ms: 1_700_000_000_000,
        updated_label: "now".into(),
        turn_count: 1,
        awaiting_approval: false,
        last_error: None,
        sync_excluded: false,
        active_origin_label: None,
        panel_origin_slug: None,
        panel_origin_id: None,
    };
    let make_hydration = |stream_text: &str| AgentHydration {
        chats: vec![summary.clone()],
        chat_details: vec![AgentChatDetail {
            summary: summary.clone(),
            active_run_id: Some("run-rtl".into()),
            active_status: AgentRunStatus::Done,
            active_stop_reason: None,
            active_error: None,
            turns: vec![AgentTurnRecord {
                id: "t1".into(),
                run_id: Some("run-rtl".into()),
                seq: 1,
                role: "assistant".into(),
                text: markdown.into(),
                thinking: None,
                contexts: Vec::new(),
                server_searches: Vec::new(),
                calls: Vec::new(),
                usage_label: None,
                stop_reason: Some("end_turn".into()),
                created_label: "12:00".into(),
            }],
            stream_tail: Some(AgentStreamTail {
                run_id: "run-stream-shift".into(),
                thinking: String::new(),
                text: stream_text.into(),
                server_searches: Vec::new(),
            }),
            active_run_is_remote: false,
            active_origin_device_name: None,
            sync_excluded: false,
            remote_cancel_requested: false,
        }],
        api_key_configured: true,
        api_key_source: "test".into(),
        default_model: "claude-opus-5-5".into(),
        settings_status: None,
        local_device_id: String::new(),
        panel_approvals: Vec::new(),
    };

    let mut state = ShellState::demo();
    state.apply_agent_hydration(make_hydration(
        "Live [Stream Link A](https://example.com/stream-a) tail.",
    ));
    state.launch_into_new_locus(PanelKey::new("agent.session", format!("chat:{chat_id}")));
    let chat_pid = state.focused_panel_id().unwrap();

    let probe = DesktopTestProbe::new();
    cx.set_global(probe.clone());
    let os_hooks = RecordingOsHooks::new();
    let mut deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    deps.os_hooks = Arc::clone(&os_hooks) as Arc<dyn superapp_desktop::OsHooks>;

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_resize(size(px(1200.0), px(900.0)));
    vcx.simulate_frame();

    // 1. RTL Hebrew + Latin-inside-RTL CoreText geometry: middle linked word gets non-empty
    // visual hitbox with PointingHand, surrounding RTL words stay IBeam, and clicking opens URL.
    let snap = probe.snapshot();
    for href in [
        "https://example.com/rtl-hebrew",
        "https://example.com/rtl-latin",
    ] {
        let seg = snap
            .selectable_links
            .iter()
            .find(|l| l.href == href)
            .unwrap_or_else(|| panic!("missing RTL/bidi hitbox for {href}"));
        assert!(
            f32::from(seg.bounds.size.width) > 10.0 && f32::from(seg.bounds.size.height) > 10.0,
            "RTL/bidi hitbox must have real visual bounds: {seg:?}"
        );
        vcx.simulate_mouse_move(seg.bounds.center(), None, Modifiers::none());
        assert_eq!(
            vcx.active_cursor_style(),
            CursorStyle::PointingHand,
            "hovering RTL/bidi link {href} must show PointingHand"
        );
        // Adjacent non-link RTL text on both left and right sides must stay IBeam.
        let left_adj = point(seg.bounds.left() - px(8.0), seg.bounds.center().y);
        vcx.simulate_mouse_move(left_adj, None, Modifiers::none());
        assert_eq!(
            vcx.active_cursor_style(),
            CursorStyle::IBeam,
            "left adjacent RTL text beside {href} must show IBeam"
        );
        let right_adj = point(seg.bounds.right() + px(8.0), seg.bounds.center().y);
        vcx.simulate_mouse_move(right_adj, None, Modifiers::none());
        assert_eq!(
            vcx.active_cursor_style(),
            CursorStyle::IBeam,
            "right adjacent RTL text beside {href} must show IBeam"
        );
        vcx.simulate_click(seg.bounds.center(), Modifiers::none());
        vcx.simulate_frame();
    }
    assert_eq!(
        *os_hooks.opened_urls.lock().unwrap(),
        vec![
            "https://example.com/rtl-hebrew".to_string(),
            "https://example.com/rtl-latin".to_string(),
        ]
    );
    os_hooks.opened_urls.lock().unwrap().clear();

    // 2. Streaming shift between MouseDown and MouseUp: if content moves another link under the
    // stationary pointer before release, MouseUp MUST NOT open the shifted link!
    let stream_a_pt = probe
        .snapshot()
        .selectable_links
        .into_iter()
        .find(|l| l.href == "https://example.com/stream-a")
        .expect("missing stream-a hitbox")
        .bounds
        .center();
    vcx.simulate_mouse_down(stream_a_pt, MouseButton::Left, Modifiers::none());
    shell.update(vcx, |s, cx| {
        s.state_mut().apply_agent_hydration(make_hydration(
            "Live [Stream Link B](https://example.com/stream-b) tail.",
        ));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    vcx.simulate_mouse_up(stream_a_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame();
    assert!(
        os_hooks.opened_urls.lock().unwrap().is_empty(),
        "MouseUp after streaming swapped a different link under pointer must not open it: {:?}",
        *os_hooks.opened_urls.lock().unwrap()
    );

    // 3. Unfocused panel external https:// link click (with real horizontal overflow camera pan
    // and an intervening frame) BOTH keeps the link stationary until MouseUp, opens URL on first
    // click, AND transfers focus + completes the deferred camera pan!
    shell.update(vcx, |s, cx| {
        for _ in 0..2 {
            s.state_mut().run_panel_action(chat_pid, "width.widen");
        }
        s.state_mut().open_child_from(
            chat_pid,
            superapp_core::NavTarget::new("mail.draft", "new", "Compose"),
            false,
        );
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    let draft_pid = shell.read_with(vcx, |s, _| s.state().focused_panel_id().unwrap());
    assert_ne!(draft_pid, chat_pid);
    assert!(
        shell.read_with(vcx, |s, _| s.state().current_locus().camera_x) > 50.0,
        "widened Agents chat + MailDraft child must scroll horizontal camera > 50px"
    );

    let ext_seg = probe
        .snapshot()
        .selectable_links
        .into_iter()
        .find(|l| l.href == "https://example.com/ext-unfocused")
        .expect("missing ext-unfocused hitbox");
    let ext_vis = ext_seg.bounds.intersect(&ext_seg.clip_bounds);
    assert!(
        f32::from(ext_vis.size.width) > 10.0 && f32::from(ext_vis.size.height) > 10.0,
        "ext-unfocused link must be visible inside scrolled viewport: bounds={:?} clip={:?}",
        ext_seg.bounds,
        ext_seg.clip_bounds
    );
    let ext_pt = ext_vis.center();
    vcx.simulate_mouse_down(ext_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    let held_ext = probe
        .snapshot()
        .selectable_links
        .into_iter()
        .find(|l| l.href == "https://example.com/ext-unfocused")
        .expect("missing ext-unfocused hitbox during press");
    assert!(
        (f32::from(held_ext.bounds.origin.x) - f32::from(ext_seg.bounds.origin.x)).abs() < 0.5,
        "deferred camera pan must keep unfocused link stationary across intervening frame before MouseUp"
    );
    vcx.simulate_mouse_up(ext_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        *os_hooks.opened_urls.lock().unwrap(),
        vec!["https://example.com/ext-unfocused".to_string()],
        "clicking external link in unfocused Agents panel must open URL on first click"
    );
    assert_eq!(
        shell.read_with(vcx, |s, _| s.state().focused_panel_id()),
        Some(chat_pid),
        "clicking external link in unfocused Agents panel must transfer panel focus"
    );
    assert!(
        shell.read_with(vcx, |s, _| s.state().current_locus().camera_x) < 1.0,
        "deferred camera pan must flush after MouseUp to bring newly focused Agents panel into view"
    );
    os_hooks.opened_urls.lock().unwrap().clear();

    // 4. Drag-selecting starting ON a link in an unfocused Agents panel while another panel's
    // editor holds focus & a selection MUST transfer focus, clear editor focus, skip opening the
    // link, and make Cmd+C copy the newly dragged Agents prose (not the old editor text)!
    shell.update(vcx, |s, cx| {
        s.state_mut().focus_panel(draft_pid);
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    vcx.simulate_keystrokes("i");
    vcx.simulate_frame();
    vcx.simulate_input("OLD_DRAFT_EDITOR_TEXT");
    vcx.simulate_keystrokes("cmd-a");
    vcx.simulate_frame();
    assert_eq!(
        shell.read_with(vcx, |s, _| s.editing_panel()),
        Some(draft_pid),
        "MailDraft editor must be actively focused before unfocused-link drag"
    );

    let ext_seg = probe
        .snapshot()
        .selectable_links
        .into_iter()
        .find(|l| l.href == "https://example.com/ext-unfocused")
        .expect("missing ext-unfocused hitbox for drag");
    let ext_vis = ext_seg.bounds.intersect(&ext_seg.clip_bounds);
    assert!(
        f32::from(ext_vis.size.width) > 10.0 && f32::from(ext_vis.size.height) > 10.0,
        "ext-unfocused link must be visible for drag test: bounds={:?} clip={:?}",
        ext_seg.bounds,
        ext_seg.clip_bounds
    );
    let drag_start = point(ext_vis.left() + px(2.0), ext_vis.center().y);
    let drag_end = point(ext_seg.bounds.right() + px(40.0), ext_vis.center().y);
    vcx.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    vcx.simulate_mouse_move(drag_end, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    vcx.simulate_mouse_up(drag_end, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();

    assert!(
        os_hooks.opened_urls.lock().unwrap().is_empty(),
        "drag-selecting starting on a link must not open the link"
    );
    assert_eq!(
        shell.read_with(vcx, |s, _| s.state().focused_panel_id()),
        Some(chat_pid),
        "drag-selecting starting on a link in an unfocused panel must transfer focus"
    );
    assert_eq!(
        shell.read_with(vcx, |s, _| s.editing_panel()),
        None,
        "drag-selecting starting on a link in an unfocused panel must clear old editor focus"
    );
    assert!(
        shell.read_with(vcx, |s, _| s.state().current_locus().camera_x) < 1.0,
        "deferred camera pan must also flush after an unfocused-link drag ends"
    );
    vcx.simulate_keystrokes("cmd-c");
    vcx.simulate_frame();
    let copied = shell.read_with(vcx, |s, _| {
        s.state()
            .effects
            .records()
            .iter()
            .rev()
            .find_map(|r| match &r.effect {
                superapp_core::Effect::CopyToClipboard { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    });
    assert!(
        copied.contains("Link") && !copied.contains("OLD_DRAFT_EDITOR_TEXT"),
        "Cmd+C after unfocused-link drag must copy newly selected Agents prose, not old draft editor text; got {copied:?}"
    );

    // 5. Dirty-gated returned-drag release: press an unfocused link (deferring camera pan),
    // drag away (clearing pressed_link), drag back to the exact starting point (head == anchor),
    // render while still held, then release -> MouseUp MUST still mark the window dirty so a
    // single dirty-gated frame flushes the deferred camera pan (and does not open the link)!
    shell.update(vcx, |s, cx| {
        s.state_mut().focus_panel(draft_pid);
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    assert!(
        shell.read_with(vcx, |s, _| s.state().current_locus().camera_x) > 50.0,
        "refocusing MailDraft must pan horizontal camera > 50px again"
    );
    let ext_seg = probe
        .snapshot()
        .selectable_links
        .into_iter()
        .find(|l| l.href == "https://example.com/ext-unfocused")
        .expect("missing ext-unfocused hitbox for returned-drag test");
    let ext_vis = ext_seg.bounds.intersect(&ext_seg.clip_bounds);
    let anchor_pt = point(ext_vis.left() + px(4.0), ext_vis.center().y);
    let away_pt = point(ext_vis.right() + px(36.0), ext_vis.center().y);
    vcx.simulate_mouse_down(anchor_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    vcx.simulate_mouse_move(away_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    vcx.simulate_mouse_move(anchor_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    assert!(
        shell.read_with(vcx, |s, _| s.state().current_locus().camera_x) > 50.0,
        "camera pan must stay deferred while drag is still held at anchor"
    );
    vcx.simulate_mouse_up(anchor_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    assert!(
        os_hooks.opened_urls.lock().unwrap().is_empty(),
        "drag away and back to anchor must not open the link"
    );
    assert!(
        shell.read_with(vcx, |s, _| s.state().current_locus().camera_x) < 1.0,
        "releasing a zero-length returned drag must notify so dirty-gated render flushes deferred camera pan"
    );
}

#[gpui::test]
fn agent_chat_link_click_pauses_in_flight_smooth_camera_spring(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, px, size};
    use std::sync::Arc;
    use superapp_core::{
        AgentChatDetail, AgentChatSummary, AgentHydration, AgentTurnRecord, PanelKey,
    };
    use superapp_desktop::{AnimMode, DesktopTestProbe, RecordingOsHooks};

    let chat_id = "019a0000-0000-7000-8000-000000000997";
    let summary = AgentChatSummary {
        id: chat_id.into(),
        title: "Smooth Camera Link Test".into(),
        model: "claude-opus-5-5".into(),
        status: AgentRunStatus::Done,
        last_preview: "Smooth camera test".into(),
        updated_ms: 1_700_000_000_000,
        updated_label: "now".into(),
        turn_count: 1,
        awaiting_approval: false,
        last_error: None,
        sync_excluded: false,
        active_origin_label: None,
        panel_origin_slug: None,
        panel_origin_id: None,
    };
    let hydration = AgentHydration {
        chats: vec![summary.clone()],
        chat_details: vec![AgentChatDetail {
            summary,
            active_run_id: Some("run-smooth".into()),
            active_status: AgentRunStatus::Done,
            active_stop_reason: None,
            active_error: None,
            turns: vec![AgentTurnRecord {
                id: "t1".into(),
                run_id: Some("run-smooth".into()),
                seq: 1,
                role: "assistant".into(),
                text: "Open [Smooth Target](https://example.com/smooth-click) right now.".into(),
                thinking: None,
                contexts: Vec::new(),
                server_searches: Vec::new(),
                calls: Vec::new(),
                usage_label: None,
                stop_reason: Some("end_turn".into()),
                created_label: "12:00".into(),
            }],
            stream_tail: None,
            active_run_is_remote: false,
            active_origin_device_name: None,
            sync_excluded: false,
            remote_cancel_requested: false,
        }],
        api_key_configured: true,
        api_key_source: "test".into(),
        default_model: "claude-opus-5-5".into(),
        settings_status: None,
        local_device_id: String::new(),
        panel_approvals: Vec::new(),
    };

    let mut state = ShellState::demo();
    state.apply_agent_hydration(hydration);
    state.launch_into_new_locus(PanelKey::new("agent.session", format!("chat:{chat_id}")));
    let chat_pid = state.focused_panel_id().unwrap();

    let probe = DesktopTestProbe::new();
    cx.set_global(probe.clone());
    let os_hooks = RecordingOsHooks::new();
    let mut deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    deps.anim_mode = AnimMode::Smooth;
    deps.os_hooks = Arc::clone(&os_hooks) as Arc<dyn superapp_desktop::OsHooks>;

    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_resize(size(px(1000.0), px(800.0)));
    vcx.simulate_frame();

    let initial_x = f32::from(
        probe
            .snapshot()
            .selectable_links
            .into_iter()
            .find(|l| l.href == "https://example.com/smooth-click")
            .expect("missing initial smooth-click hitbox")
            .bounds
            .origin
            .x,
    );

    // Widen Agents chat + open a child panel so total width > 12u and starts an in-flight smooth
    // camera glide to the right while the Agents link is still visible on screen.
    shell.update(vcx, |s, cx| {
        for _ in 0..3 {
            s.state_mut().run_panel_action(chat_pid, "width.widen");
        }
        s.state_mut().open_child_from(
            chat_pid,
            superapp_core::NavTarget::new("mail.draft", "new", "Compose"),
            false,
        );
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();

    let before_seg = probe
        .snapshot()
        .selectable_links
        .into_iter()
        .find(|l| l.href == "https://example.com/smooth-click")
        .expect("missing smooth-click hitbox");
    assert!(
        f32::from(before_seg.bounds.origin.x) < initial_x - 0.5,
        "smooth camera glide must be genuinely in flight before MouseDown (initial={initial_x}, before={:?})",
        before_seg.bounds
    );
    let before_vis = before_seg.bounds.intersect(&before_seg.clip_bounds);
    let click_pt = before_vis.center();

    // Press MouseDown mid-glide, step several real 16ms frames while holding, and verify the link
    // stays frozen at the exact same horizontal coordinate so MouseUp opens it on the first click!
    vcx.simulate_mouse_down(click_pt, MouseButton::Left, Modifiers::none());
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(16));
        vcx.simulate_frame();
    }
    let held_seg = probe
        .snapshot()
        .selectable_links
        .into_iter()
        .find(|l| l.href == "https://example.com/smooth-click")
        .expect("missing held smooth-click hitbox");
    assert!(
        (f32::from(held_seg.bounds.origin.x) - f32::from(before_seg.bounds.origin.x)).abs() < 0.5,
        "in-flight smooth camera spring must pause while a link is pressed (before={:?}, held={:?})",
        before_seg.bounds,
        held_seg.bounds
    );
    vcx.simulate_mouse_up(click_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        *os_hooks.opened_urls.lock().unwrap(),
        vec!["https://example.com/smooth-click".to_string()],
        "MouseUp after paused in-flight camera spring must activate the pressed link"
    );
    // Deferred camera pan must resume smoothly back toward the newly focused Agents panel.
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(16));
        vcx.simulate_frame();
    }
    let resumed_seg = probe
        .snapshot()
        .selectable_links
        .into_iter()
        .find(|l| l.href == "https://example.com/smooth-click")
        .expect("missing resumed smooth-click hitbox");
    assert!(
        f32::from(resumed_seg.bounds.origin.x) > f32::from(held_seg.bounds.origin.x) + 0.5,
        "deferred camera pan must resume toward focused Agents panel after MouseUp (held={:?}, resumed={:?})",
        held_seg.bounds,
        resumed_seg.bounds
    );
}

#[gpui::test]
fn desktop_agents_code_block_copy_button_e2e(cx: &mut TestAppContext) {
    use gpui::{Modifiers, px, size};
    use std::time::Duration;
    use superapp_core::{
        AgentChatDetail, AgentChatSummary, AgentHydration, AgentStreamTail, AgentTurnRecord,
        Effect, PanelKey,
    };
    use superapp_desktop::DesktopTestProbe;

    let chat_id = "019a0000-0000-7000-8000-000000000998";
    let sql_code = "SELECT id, subject\nFROM threads\nWHERE unread = 1;";
    let shell_code = "git status -sb && cargo test";
    let stream_initial = "echo step-1";
    let stream_updated = "echo step-1\necho step-2";

    let summary = AgentChatSummary {
        id: chat_id.into(),
        title: "Code Copy Test".into(),
        model: "claude-opus-5-5".into(),
        status: AgentRunStatus::Streaming,
        last_preview: "Code blocks".into(),
        updated_ms: 1_700_000_000_000,
        updated_label: "now".into(),
        turn_count: 1,
        awaiting_approval: false,
        last_error: None,
        sync_excluded: false,
        active_origin_label: None,
        panel_origin_slug: None,
        panel_origin_id: None,
    };
    let assistant_md = format!(
        "Run this query:\n\n```sql\n{sql_code}\n```\n\n- Next step:\n\n  ```sh\n  {shell_code}\n  ```"
    );
    let make_hydration = |stream_code: &str| AgentHydration {
        chats: vec![summary.clone()],
        chat_details: vec![AgentChatDetail {
            summary: summary.clone(),
            active_run_id: Some("run-copy".into()),
            active_status: AgentRunStatus::Streaming,
            active_stop_reason: None,
            active_error: None,
            turns: vec![AgentTurnRecord {
                id: "t1".into(),
                run_id: Some("run-copy".into()),
                seq: 1,
                role: "assistant".into(),
                text: assistant_md.clone(),
                thinking: None,
                contexts: Vec::new(),
                server_searches: Vec::new(),
                calls: Vec::new(),
                usage_label: None,
                stop_reason: Some("end_turn".into()),
                created_label: "12:00".into(),
            }],
            stream_tail: Some(AgentStreamTail {
                run_id: "run-copy".into(),
                thinking: String::new(),
                text: format!("Drafting command:\n\n```sh\n{stream_code}"),
                server_searches: Vec::new(),
            }),
            active_run_is_remote: false,
            active_origin_device_name: None,
            sync_excluded: false,
            remote_cancel_requested: false,
        }],
        api_key_configured: true,
        api_key_source: "test".into(),
        default_model: "claude-opus-5-5".into(),
        settings_status: None,
        local_device_id: String::new(),
        panel_approvals: Vec::new(),
    };

    let mut state = ShellState::demo();
    state.apply_agent_hydration(make_hydration(stream_initial));
    state.launch_into_new_locus(PanelKey::new("agent.session", format!("chat:{chat_id}")));
    let chat_pid = state.focused_panel_id().unwrap();

    let probe = DesktopTestProbe::new();
    cx.set_global(probe.clone());
    let deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_resize(size(px(1000.0), px(900.0)));
    vcx.simulate_frame();

    let btns: Vec<_> = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .filter(|b| b.panel_id == chat_pid)
        .collect();
    assert_eq!(
        btns.len(),
        3,
        "expected Copy buttons for top-level, nested-in-list, and streaming code blocks: {btns:?}"
    );
    assert!(btns.iter().all(|b| !b.copied));
    for b in &btns {
        let vis = b.bounds.intersect(&b.clip_bounds);
        assert!(
            f32::from(vis.size.width) > 20.0 && f32::from(vis.size.height) > 12.0,
            "Copy button must be visible inside panel clip: {b:?}"
        );
    }

    // 1. Click Copy on code block #1 (multi-line SQL)
    vcx.simulate_click(btns[0].bounds.center(), Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some(sql_code.to_string()),
        "clicking Copy #1 must copy exact multi-line SQL"
    );
    shell.read_with(vcx, |s, _| {
        assert!(
            s.state().effects.records().iter().any(|e| matches!(
                &e.effect,
                Effect::CopyToClipboard { text, .. } if text == sql_code
            )),
            "CopyCodeBlock must log Effect::CopyToClipboard"
        );
    });
    let after1: Vec<_> = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .filter(|b| b.panel_id == chat_pid)
        .collect();
    assert!(after1[0].copied, "button #1 must show copied feedback");
    assert!(!after1[1].copied, "button #2 must remain uncopied");
    assert!(!after1[2].copied, "button #3 must remain uncopied");

    // 2. Click Copy on code block #2 (nested inside list item) before the 1.5s timer expires
    vcx.simulate_click(after1[1].bounds.center(), Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some(shell_code.to_string()),
        "clicking Copy #2 must copy exact nested list code block text"
    );
    let after2: Vec<_> = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .filter(|b| b.panel_id == chat_pid)
        .collect();
    assert!(!after2[0].copied, "button #1 must revert once #2 is copied");
    assert!(after2[1].copied, "button #2 must show copied feedback");

    // 3. Advancing past the 1.5s reset timer returns button #2 back to Copy
    vcx.background_executor
        .advance_clock(Duration::from_millis(1600));
    vcx.run_until_parked();
    vcx.simulate_frame();
    let after_timer: Vec<_> = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .filter(|b| b.panel_id == chat_pid)
        .collect();
    assert!(
        after_timer.iter().all(|b| !b.copied),
        "copied state must auto-reset after 1.5s: {after_timer:?}"
    );

    // 4. Copying a streaming code block flips it to copied; receiving new tokens resets it so the
    //    user knows updated text is available, and copying again grabs the updated text!
    vcx.simulate_click(after_timer[2].bounds.center(), Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some(stream_initial.to_string())
    );
    let after_stream_copy: Vec<_> = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .filter(|b| b.panel_id == chat_pid)
        .collect();
    assert!(after_stream_copy[2].copied);

    shell.update(vcx, |s, cx| {
        assert!(s.state_mut().apply_agent_stream_delta(
            chat_id,
            AgentStreamTail {
                run_id: "run-copy".into(),
                thinking: String::new(),
                text: format!("Drafting command:\n\n```sh\n{stream_updated}"),
                server_searches: Vec::new(),
            },
        ));
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    let after_stream_delta: Vec<_> = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .filter(|b| b.panel_id == chat_pid)
        .collect();
    assert!(
        !after_stream_delta[2].copied,
        "streaming additional tokens into a copied code block must reset its copied badge"
    );
    vcx.simulate_click(after_stream_delta[2].bounds.center(), Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some(stream_updated.to_string())
    );
}

#[gpui::test]
fn desktop_agents_code_block_copy_unfocused_overflow_overview_and_sidebar_e2e(
    cx: &mut TestAppContext,
) {
    use gpui::{ClipboardItem, Modifiers, MouseButton, point, px, size};
    use superapp_core::{
        AgentChatDetail, AgentChatSummary, AgentHydration, AgentTurnRecord, PanelKey,
    };
    use superapp_desktop::{AnimMode, DesktopTestProbe};

    let chat_id = "019a0000-0000-7000-8000-000000000999";
    let code_text = "cargo test --workspace";
    let summary = AgentChatSummary {
        id: chat_id.into(),
        title: "Unfocused Copy Test".into(),
        model: "claude-opus-5-5".into(),
        status: AgentRunStatus::Done,
        last_preview: "Unfocused copy".into(),
        updated_ms: 1_700_000_000_000,
        updated_label: "now".into(),
        turn_count: 1,
        awaiting_approval: false,
        last_error: None,
        sync_excluded: false,
        active_origin_label: None,
        panel_origin_slug: None,
        panel_origin_id: None,
    };
    let hydration = AgentHydration {
        chats: vec![summary.clone()],
        chat_details: vec![AgentChatDetail {
            summary,
            active_run_id: Some("run-unfocused-copy".into()),
            active_status: AgentRunStatus::Done,
            active_stop_reason: None,
            active_error: None,
            turns: vec![AgentTurnRecord {
                id: "t1".into(),
                run_id: Some("run-unfocused-copy".into()),
                seq: 1,
                role: "assistant".into(),
                text: format!("Run:\n\n```sh\n{code_text}\n```"),
                thinking: None,
                contexts: Vec::new(),
                server_searches: Vec::new(),
                calls: Vec::new(),
                usage_label: None,
                stop_reason: Some("end_turn".into()),
                created_label: "12:00".into(),
            }],
            stream_tail: None,
            active_run_is_remote: false,
            active_origin_device_name: None,
            sync_excluded: false,
            remote_cancel_requested: false,
        }],
        api_key_configured: true,
        api_key_source: "test".into(),
        default_model: "claude-opus-5-5".into(),
        settings_status: None,
        local_device_id: String::new(),
        panel_approvals: Vec::new(),
    };

    let mut state = ShellState::demo();
    state.apply_agent_hydration(hydration.clone());
    state.launch_into_new_locus(PanelKey::new("agent.session", format!("chat:{chat_id}")));
    let chat_pid = state.focused_panel_id().unwrap();

    let probe = DesktopTestProbe::new();
    cx.set_global(probe.clone());
    let deps = ShellDeps::for_test(state, MailRuntimeMode::Disabled);
    let (shell, vcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, deps));
    vcx.activate_window();
    vcx.simulate_resize(size(px(1000.0), px(800.0)));
    vcx.simulate_frame();

    // 1. Widen Agents chat + open a child MailDraft so total width overflows horizontally and the
    //    camera scrolls > 50px right while the unfocused Agents panel's Copy button stays visible.
    shell.update(vcx, |s, cx| {
        for _ in 0..2 {
            s.state_mut().run_panel_action(chat_pid, "width.widen");
        }
        s.state_mut().open_child_from(
            chat_pid,
            superapp_core::NavTarget::new("mail.draft", "new", "Compose"),
            false,
        );
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    let draft_pid = shell.read_with(vcx, |s, _| s.state().focused_panel_id().unwrap());
    assert_ne!(draft_pid, chat_pid);
    assert!(
        shell.read_with(vcx, |s, _| s.state().current_locus().camera_x) > 50.0,
        "widened Agents chat + child must scroll horizontal camera > 50px"
    );

    let before_btn = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .find(|b| b.panel_id == chat_pid)
        .expect("missing Copy button in unfocused overflowing Agents panel");
    let vis = before_btn.bounds.intersect(&before_btn.clip_bounds);
    assert!(
        f32::from(vis.size.width) > 20.0 && f32::from(vis.size.height) > 12.0,
        "Copy button must be visible inside scrolled viewport: {before_btn:?}"
    );
    let click_pt = vis.center();

    // MouseDown with an intervening frame BEFORE MouseUp MUST hold the camera stationary so the
    // Copy button does not slide out from under the cursor and first click succeeds!
    vcx.simulate_mouse_down(click_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    let held_btn = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .find(|b| b.panel_id == chat_pid)
        .expect("missing Copy button during press");
    assert!(
        (f32::from(held_btn.bounds.origin.x) - f32::from(before_btn.bounds.origin.x)).abs() < 0.5,
        "camera pan must be deferred while Copy button is pressed (before={:?}, held={:?})",
        before_btn.bounds,
        held_btn.bounds
    );
    vcx.simulate_mouse_up(click_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some(code_text.to_string()),
        "clicking Copy in unfocused horizontally overflowing Agents panel must copy on first click"
    );
    assert_eq!(
        shell.read_with(vcx, |s, _| s.state().focused_panel_id()),
        Some(chat_pid),
        "clicking Copy in unfocused Agents panel must transfer focus"
    );
    assert!(
        shell.read_with(vcx, |s, _| s.state().current_locus().camera_x) < 1.0,
        "deferred camera pan must flush after MouseUp"
    );
    assert!(
        probe
            .snapshot()
            .code_copy_buttons
            .into_iter()
            .find(|b| b.panel_id == chat_pid)
            .expect("missing Copy button after click")
            .copied
    );

    // 2. Pressing Copy in an unfocused overflowing panel, dragging OFF the button, and releasing
    //    must cancel the copy cleanly AND still release the deferred camera pan!
    vcx.write_to_clipboard(ClipboardItem::new_string("sentinel-before-cancel".into()));
    shell.update(vcx, |s, cx| {
        s.state_mut().focus_panel(draft_pid);
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    assert!(shell.read_with(vcx, |s, _| s.state().current_locus().camera_x) > 50.0);
    let cancel_btn = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .find(|b| b.panel_id == chat_pid)
        .expect("missing Copy button for drag-off test");
    let cancel_pt = cancel_btn.bounds.intersect(&cancel_btn.clip_bounds).center();
    vcx.simulate_mouse_down(cancel_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame_if_dirty();
    let drag_off_pt = point(cancel_pt.x - px(120.0), cancel_pt.y + px(80.0));
    vcx.simulate_mouse_move(drag_off_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(drag_off_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some("sentinel-before-cancel".to_string()),
        "dragging off Copy before MouseUp must not copy"
    );
    assert!(
        shell.read_with(vcx, |s, _| s.state().current_locus().camera_x) < 1.0,
        "deferred camera pan must still flush after drag-off MouseUp"
    );

    // 3. In Overview (non-interactive miniature), clicking the Copy button must be a no-op.
    vcx.write_to_clipboard(ClipboardItem::new_string("sentinel-overview".into()));
    vcx.simulate_keystrokes("cmd-o");
    vcx.simulate_frame();
    shell.read_with(vcx, |s, _| {
        assert!(s.state().overview_open, "cmd-o must open Overview");
    });
    let ov_btn = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .find(|b| b.panel_id == chat_pid)
        .expect("Copy button layout must stay mounted in Overview (zero zoom reflow)");
    vcx.simulate_click(ov_btn.bounds.center(), Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some("sentinel-overview".to_string()),
        "clicking Copy while Overview is open must be a no-op"
    );

    // 4. Copy button inside an Agents chat mounted in the right Sidebar works cleanly.
    vcx.simulate_keystrokes("escape");
    vcx.simulate_frame();
    shell.update(vcx, |s, cx| {
        assert!(!s.state().overview_open, "escape must close Overview");
        s.state_mut().launch_into_new_locus(PanelKey::new("mail.inbox", "inbox"));
        s.state_mut()
            .launch_into_sidebar(PanelKey::new("agent.session", format!("chat:{chat_id}")), true);
        s.notify_state_changed_now(cx);
    });
    vcx.simulate_frame();
    let sb_pid = shell.read_with(vcx, |s, _| s.state().focused_panel_id().unwrap());
    let sb_btn = probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .find(|b| b.panel_id == sb_pid)
        .expect("missing Copy button in Sidebar Agents panel");
    vcx.simulate_click(sb_btn.bounds.center(), Modifiers::none());
    vcx.simulate_frame();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some(code_text.to_string()),
        "clicking Copy in Sidebar Agents panel must copy code block"
    );
    assert!(
        probe
            .snapshot()
            .code_copy_buttons
            .into_iter()
            .find(|b| b.panel_id == sb_pid)
            .expect("missing Sidebar Copy button after click")
            .copied
    );

    // 5. Smooth in-flight camera glide also pauses while Copy button is held and resumes on MouseUp.
    let mut smooth_state = ShellState::demo();
    smooth_state.apply_agent_hydration(hydration);
    smooth_state.launch_into_new_locus(PanelKey::new("agent.session", format!("chat:{chat_id}")));
    let smooth_pid = smooth_state.focused_panel_id().unwrap();
    let smooth_probe = DesktopTestProbe::new();
    cx.set_global(smooth_probe.clone());
    let mut smooth_deps = ShellDeps::for_test(smooth_state, MailRuntimeMode::Disabled);
    smooth_deps.anim_mode = AnimMode::Smooth;
    let (smooth_shell, svcx) =
        cx.add_window_view(|window, cx| SuperappShell::new_with_deps(window, cx, smooth_deps));
    svcx.activate_window();
    svcx.simulate_resize(size(px(1000.0), px(800.0)));
    svcx.simulate_frame();
    svcx.write_to_clipboard(ClipboardItem::new_string("sentinel-smooth".into()));

    smooth_shell.update(svcx, |s, cx| {
        for _ in 0..2 {
            s.state_mut().run_panel_action(smooth_pid, "width.widen");
        }
        s.state_mut().open_child_from(
            smooth_pid,
            superapp_core::NavTarget::new("mail.draft", "new", "Compose"),
            false,
        );
        s.notify_state_changed_now(cx);
    });
    svcx.simulate_frame();
    let smooth_before = smooth_probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .find(|b| b.panel_id == smooth_pid)
        .expect("missing smooth Copy button");
    let smooth_pt = smooth_before
        .bounds
        .intersect(&smooth_before.clip_bounds)
        .center();
    svcx.simulate_mouse_down(smooth_pt, MouseButton::Left, Modifiers::none());
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(16));
        svcx.simulate_frame();
    }
    let smooth_held = smooth_probe
        .snapshot()
        .code_copy_buttons
        .into_iter()
        .find(|b| b.panel_id == smooth_pid)
        .expect("missing held smooth Copy button");
    assert!(
        (f32::from(smooth_held.bounds.origin.x) - f32::from(smooth_before.bounds.origin.x)).abs()
            < 0.5,
        "in-flight smooth camera glide must pause while Copy button is held (before={:?}, held={:?})",
        smooth_before.bounds,
        smooth_held.bounds
    );
    svcx.simulate_mouse_up(smooth_pt, MouseButton::Left, Modifiers::none());
    svcx.simulate_frame();
    assert_eq!(
        svcx.read_from_clipboard().and_then(|c| c.text()),
        Some(code_text.to_string()),
        "releasing Copy after paused smooth glide must copy on first click"
    );
}
