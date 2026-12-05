//! Live `superapp-agents` runtime host integration for the macOS GPUI desktop shell:
//! - Purely async `smol::channel` `AgentEngine` wakeup bridge (0% idle CPU, zero blocking
//!   `Condvar`, safe inside GPUI `VisualTestContext`)
//! - `AgentEvent` -> `ShellState` application (hydration, `ChatCreated` panel re-keying,
//!   throttled live streaming tail, synchronous `CoreShell` tool execution, effect outcomes)
//! - Synchronizes open live chat IDs to `AgentEngine` and refreshes live SQL Explorer snapshots.

use std::sync::Arc;

use gpui::Context;
use superapp_agents::{AgentCredentialStore, AgentEngine, AgentEngineConfig, AgentEvent};
use superapp_core::PanelId;

use super::SuperappShell;
use super::deps::AgentRuntimeMode;

impl SuperappShell {
    pub(super) fn start_agent_runtime(
        &mut self,
        mode: AgentRuntimeMode,
        defer_startup_sweep: bool,
        cx: &mut Context<Self>,
    ) {
        let (engine, wake_rx) = match mode {
            AgentRuntimeMode::Disabled => return,
            AgentRuntimeMode::Injected { engine, wake_rx } => (engine, wake_rx),
            AgentRuntimeMode::Production => {
                let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
                let mut config = AgentEngineConfig::macos_default();
                config.defer_startup_sweep = defer_startup_sweep;
                // Ensure v2 -> v3 migration completed even if SyncRuntimeMode was Disabled.
                if let Ok(db_path) = superapp_storage::ensure_unified_db(&config.data_dir) {
                    let _ = superapp_agents::migrate_agents_schema_at_startup(
                        &db_path,
                        &config.data_dir,
                    );
                }

                #[cfg(target_os = "macos")]
                let vault = self.shared_secret_vault(&config.data_dir);

                #[cfg(target_os = "macos")]
                let creds: Arc<dyn AgentCredentialStore> = Arc::new(
                    superapp_agents::MacAgentKeychainStore::with_vault(
                        config.data_dir.clone(),
                        Arc::clone(&vault),
                    ),
                );
                #[cfg(not(target_os = "macos"))]
                let creds: Arc<dyn AgentCredentialStore> =
                    Arc::new(superapp_agents::MemoryAgentCredentialStore::default());

                #[cfg(target_os = "macos")]
                let mail_creds: Option<Arc<dyn superapp_mail::CredentialStore>> =
                    Some(Arc::new(superapp_mail::MacKeychainStore::with_vault(vault)));
                #[cfg(not(target_os = "macos"))]
                let mail_creds: Option<Arc<dyn superapp_mail::CredentialStore>> = None;

                let engine = match AgentEngine::start(config, creds, mail_creds, move || {
                    let _ = wake_tx.try_send(());
                }) {
                    Ok(e) => Arc::new(e),
                    Err(err) => {
                        self.state.apply_agent_effect_outcome(
                            None,
                            false,
                            format!("Agent engine failed to start: {err}"),
                        );
                        return;
                    }
                };
                (engine, Some(wake_rx))
            }
        };

        if let Some(ref sync_eng) = self.sync_engine {
            let s = Arc::clone(sync_eng);
            engine.set_on_db_mutated(Arc::new(move || s.kick()));
        }
        if let Some(ref cal_eng) = self.calendar_engine {
            engine.set_calendar_engine(Arc::clone(cal_eng));
        }
        if let Some(ref files_eng) = self.files_engine {
            engine.set_files_engine(Arc::clone(files_eng));
        }
        self.agent_engine = Some(engine);
        self.wire_agent_terminal_reader();
        self.sync_open_agent_chats();
        self.refresh_sql_explorer_snapshot_async(cx);
        self.poll_agent_runtime(cx);

        let Some(rx) = wake_rx else {
            return;
        };

        self._agent_host_task = Some(cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                let alive = this
                    .update(cx, |shell, cx| {
                        shell.poll_agent_runtime(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    pub(super) fn poll_agent_runtime(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.agent_engine.clone() else {
            return;
        };
        let events = engine.drain_events();
        if events.is_empty() {
            return;
        }

        let mut changed = false;
        for ev in events {
            match ev {
                AgentEvent::Hydrated(hydration) => {
                    self.state.apply_agent_hydration(hydration);
                    if let Some(ref cp) = self.custom_panel_engine {
                        cp.notify_table_slice_changed(superapp_core::AGENT_REACTIVE_TABLES);
                    }
                    changed = true;
                }
                AgentEvent::ChatCreated { panel_id, chat_id } => {
                    self.state
                        .apply_agent_chat_created(PanelId(panel_id), chat_id);
                    changed = true;
                }
                AgentEvent::StreamDelta { chat_id, tail } => {
                    if self.state.apply_agent_stream_delta(&chat_id, tail) {
                        changed = true;
                    }
                }
                AgentEvent::ExecuteCoreAction {
                    chat_id,
                    run_id,
                    call_id,
                    action_name,
                    input_json,
                } => {
                    // Guard against stale queued actions from timed-out, stopped, or deleted runs.
                    if !engine.is_call_live(&run_id, &call_id) {
                        continue;
                    }
                    if action_name == "panels.context" {
                        self.refresh_all_terminal_context_excerpts();
                    }
                    // Refresh wall-clock BEFORE executing calendar CoreShell actions so
                    // `calendar.apply_availability_slot` always enforces exact 5-minute freshness.
                    self.refresh_calendar_clock();
                    // §5.6 Off-UI-Thread Draft Upsert Law: `execute_agent_core_action` embeds any
                    // mutated draft directly inside `Effect::AgentCoreActionResult.draft_to_persist`
                    // so `AgentEngine` persists it off the UI thread strictly BEFORE resolving
                    // `core_waiters` (zero UI-thread SQLite stalls!).
                    let _ = self.state.execute_agent_core_action(
                        &chat_id,
                        call_id,
                        &action_name,
                        &input_json,
                    );
                    self.animate_camera_to_focus();
                    changed = true;
                }
                AgentEvent::CustomPanelsChanged {
                    chat_id,
                    reload_slug,
                    closed_slug,
                    open_panel_input_json,
                } => {
                    if let Some(ref slug) = closed_slug {
                        self.state.close_custom_panels_by_slug(slug);
                    }
                    if let Some(ref cp_engine) = self.custom_panel_engine {
                        cp_engine.notify_db_changed(reload_slug, closed_slug);
                    }
                    if let Some(ref open_json) = open_panel_input_json {
                        self.state.open_panel_from_agent(&chat_id, open_json);
                        self.animate_camera_to_focus();
                    }
                    self.refresh_sql_explorer_snapshot_async(cx);
                    changed = true;
                }
                AgentEvent::OpenTransientCustomPanel {
                    chat_id,
                    spec,
                    open_panel_input_json,
                } => {
                    let meta = spec.to_meta();
                    if let Some(ref cp_engine) = self.custom_panel_engine {
                        cp_engine.register_transient(spec);
                    }
                    self.state.register_transient_custom_panel(meta);
                    self.state
                        .open_panel_from_agent(&chat_id, &open_panel_input_json);
                    self.sync_open_custom_panels();
                    self.animate_camera_to_focus();
                    changed = true;
                }
                AgentEvent::EffectOutcome {
                    effect_id,
                    ok,
                    message,
                } => {
                    self.state
                        .apply_agent_effect_outcome(effect_id, ok, message);
                    changed = true;
                }
            }
        }

        if changed {
            self.sync_open_agent_chats();
            self.flush_effects(cx);
            self.notify_state_changed(cx);
        }
    }

    pub(super) fn sync_open_agent_chats(&mut self) {
        let Some(ref engine) = self.agent_engine else {
            return;
        };
        let open_ids = self.state.open_agent_chat_ids();
        if open_ids != self.last_open_agent_chats {
            self.last_open_agent_chats = open_ids.clone();
            engine.set_open_chats(open_ids);
        }
    }

    fn sql_db_path(&self) -> Option<std::path::PathBuf> {
        self.agent_engine
            .as_ref()
            .map(|e| e.db_path().to_path_buf())
            .or_else(|| self.mail_engine.as_ref().map(|e| e.db_path().to_path_buf()))
            .or_else(|| self.rss_engine.as_ref().map(|e| e.db_path().to_path_buf()))
    }

    /// Loads the unified `superapp.db` SQL Explorer snapshot off the UI thread (coalesced so
    /// typing, scrolling, and agent streaming NEVER stall on database table scans).
    pub(super) fn refresh_sql_explorer_snapshot_async(&mut self, cx: &mut Context<Self>) {
        if self.sql_refresh_in_flight {
            return;
        }
        let Some(path) = self.sql_db_path() else {
            return;
        };
        let rss_fence = self.rss_engine.clone();
        self.sql_refresh_in_flight = true;
        let bg = cx.background_executor().spawn(async move {
            if let Some(rss) = rss_fence {
                rss.after_local_writes_blocking();
            }
            superapp_storage::load_sql_explorer_snapshot(&path, superapp_core::default_registry())
        });
        self._sql_refresh_task = Some(cx.spawn(async move |this, cx| {
            let res = bg.await;
            let _ = this.update(cx, |shell, cx| {
                shell.sql_refresh_in_flight = false;
                if let Ok(snapshot) = res {
                    shell.state.apply_sql_explorer_snapshot(snapshot);
                    shell.flush_effects(cx);
                    shell.invalidate_view_caches();
                    cx.notify();
                }
            });
        }));
    }

    /// Loads a paginated / sorted / live-filtered page for ONE SQL Explorer panel off the UI
    /// thread without cancelling sibling panels, debouncing rapid filter keystrokes and
    /// cooperatively cancelling any superseded SQLite scan via `progress_handler`.
    pub(super) fn load_sql_table_page_async(
        &mut self,
        mut req: superapp_storage::SqlPageRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.sql_db_path() else {
            return;
        };
        let panel_key = req.panel_id.unwrap_or(0);
        let req_id = req.request_id;
        let debounce = req.offset == 0 && !req.filter_text.is_empty();

        // Immediately cancel any previous in-flight SQLite scan for this panel!
        if let Some((_, prev_cancel, _)) = self.sql_page_tasks.get(&panel_key) {
            prev_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        // Prune entries for closed panels (cancelling their in-flight scans too).
        self.sql_page_tasks.retain(|&pid, (_, cancel, _)| {
            let keep = pid == panel_key
                || self.state.panels.contains_key(&superapp_core::PanelId(pid));
            if !keep {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            keep
        });

        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_bg = std::sync::Arc::clone(&cancel);
        req.cancel = Some(std::sync::Arc::clone(&cancel));

        let req_fallback_table = req.table_name.clone();
        let req_fallback_offset = req.offset;
        let req_fallback_limit = req.limit;
        let req_fallback_ob = req.order_by.clone();
        let req_fallback_od = req.order_desc;
        let req_fallback_filter = req.filter_text.clone();
        let req_fallback_pid = req.panel_id;

        let rss_fence = self.rss_engine.clone();
        let task = cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(90))
                    .await;
                if cancel_bg.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
            }
            let bg = cx.background_executor().spawn(async move {
                if let Some(rss) = rss_fence {
                    rss.after_local_writes_blocking();
                }
                superapp_storage::load_sql_table_page(&path, &req)
            });
            let res = bg.await;
            let _ = this.update(cx, |shell, cx| {
                if shell
                    .sql_page_tasks
                    .get(&panel_key)
                    .is_some_and(|(cur, _, _)| *cur != req_id)
                {
                    return;
                }
                let page = match res {
                    Ok(Some(p)) => p,
                    Ok(None) => superapp_core::SqlTablePageData {
                        panel_id: req_fallback_pid,
                        request_id: req_id,
                        table_name: req_fallback_table,
                        row_offset: req_fallback_offset,
                        page_size: req_fallback_limit,
                        order_by: req_fallback_ob,
                        order_desc: req_fallback_od,
                        active_filter: req_fallback_filter,
                        error: Some("Table is no longer available.".into()),
                        ..Default::default()
                    },
                    Err(e) => superapp_core::SqlTablePageData {
                        panel_id: req_fallback_pid,
                        request_id: req_id,
                        table_name: req_fallback_table,
                        row_offset: req_fallback_offset,
                        page_size: req_fallback_limit,
                        order_by: req_fallback_ob,
                        order_desc: req_fallback_od,
                        active_filter: req_fallback_filter,
                        error: Some(format!("SQLite error: {e}")),
                        ..Default::default()
                    },
                };
                shell.state.apply_sql_table_page(page);
                shell.flush_effects(cx);
                shell.invalidate_view_caches();
                cx.notify();
            });
        });
        self.sql_page_tasks.insert(panel_key, (req_id, cancel, task));
    }

    /// Loads an unclipped single-row record for `sql.row` off the UI thread, keyed per
    /// `(table_name, row_key)` so hydrating multiple inspectors never cancels earlier loads and
    /// every request always resolves to a terminal success or error state.
    pub(super) fn load_sql_row_detail_async(
        &mut self,
        req: superapp_storage::SqlRowDetailRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.sql_db_path() else {
            return;
        };
        self.sql_row_gen = self.sql_row_gen.wrapping_add(1);
        let gen_id = self.sql_row_gen;
        let map_key = (req.table_name.clone(), req.row_key.clone());
        let map_key_cb = map_key.clone();
        let req_id = req.request_id;
        let fallback_table = req.table_name.clone();
        let fallback_row_key = req.row_key.clone();
        let fallback_loc = req.locator.clone();

        let rss_fence = self.rss_engine.clone();
        let bg = cx.background_executor().spawn(async move {
            if let Some(rss) = rss_fence {
                rss.after_local_writes_blocking();
            }
            superapp_storage::load_sql_row_detail(&path, &req)
        });
        let task = cx.spawn(async move |this, cx| {
            let res = bg.await;
            let _ = this.update(cx, |shell, cx| {
                if shell
                    .sql_row_tasks
                    .get(&map_key_cb)
                    .is_some_and(|(cur, _)| *cur != gen_id)
                {
                    return;
                }
                shell.sql_row_tasks.remove(&map_key_cb);
                let detail = match res {
                    Ok(Some(d)) => d,
                    Ok(None) => superapp_core::SqlRowDetail {
                        table_name: fallback_table,
                        row_key: fallback_row_key,
                        request_id: req_id,
                        locator: Some(fallback_loc),
                        fields: Vec::new(),
                        provenance_sql: None,
                        error: Some("Row no longer exists (deleted or primary key changed).".into()),
                    },
                    Err(e) => superapp_core::SqlRowDetail {
                        table_name: fallback_table,
                        row_key: fallback_row_key,
                        request_id: req_id,
                        locator: Some(fallback_loc),
                        fields: Vec::new(),
                        provenance_sql: None,
                        error: Some(format!("SQLite error: {e}")),
                    },
                };
                shell.state.apply_sql_row_detail(detail);
                shell.invalidate_view_caches();
                cx.notify();
            });
        });
        self.sql_row_tasks.insert(map_key, (gen_id, task));
    }
}
