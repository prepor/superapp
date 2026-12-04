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
    vcx.simulate_keystrokes("right");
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
