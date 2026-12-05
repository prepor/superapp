//! Live `superapp-custom-panels` QuickJS runtime host integration for the macOS GPUI desktop shell:
//! - Purely async `smol::channel` wakeup bridge (0% idle CPU, zero blocking `Condvar`,
//!   safe inside GPUI `VisualTestContext`)
//! - `CustomPanelEvent` -> `ShellState` application (hydration, snapshots, unmounts, JS panel nav,
//!   safe `AutoRun` `CoreShell` actions, audit records, closed slugs, effect outcomes)
//! - Synchronizes currently mounted `PanelState::CustomPanel` instances & viewports to
//!   `CustomPanelEngine`.

use std::sync::Arc;

use gpui::Context;
use superapp_core::PanelId;
use superapp_custom_panels::{CustomPanelConfig, CustomPanelEngine, CustomPanelEvent};

use super::SuperappShell;
use super::deps::CustomPanelRuntimeMode;

impl SuperappShell {
    pub(super) fn start_custom_panel_runtime(
        &mut self,
        mode: CustomPanelRuntimeMode,
        cx: &mut Context<Self>,
    ) {
        let (engine, wake_rx) = match mode {
            CustomPanelRuntimeMode::Disabled => return,
            CustomPanelRuntimeMode::Injected { engine, wake_rx } => (engine, wake_rx),
            CustomPanelRuntimeMode::Production => {
                let (wake_tx, wake_rx) = smol::channel::bounded::<()>(1);
                let config = CustomPanelConfig::macos_default();
                let engine = match CustomPanelEngine::start(config, move || {
                    let _ = wake_tx.try_send(());
                }) {
                    Ok(e) => Arc::new(e),
                    Err(err) => {
                        self.state.apply_custom_panel_effect_outcome(
                            None,
                            false,
                            format!("Custom panels engine failed to start: {err}"),
                        );
                        return;
                    }
                };
                (engine, Some(wake_rx))
            }
        };

        if let Some(ref notes_eng) = self.notes_engine {
            let n = Arc::clone(notes_eng);
            engine.set_before_sql_hook(Arc::new(move || {
                n.flush_blocking(std::time::Duration::from_secs(2))
            }));
        }
        if let Some(ref rss) = self.rss_engine {
            let rss_c = Arc::clone(rss);
            engine.set_before_sql_read_fence(Arc::new(move || {
                rss_c.after_local_writes_blocking();
            }));
        }
        self.custom_panel_engine = Some(engine);
        self.sync_open_custom_panels();
        self.poll_custom_panel_runtime(cx);

        let Some(rx) = wake_rx else {
            return;
        };

        self._custom_panel_host_task = Some(cx.spawn(async move |this, cx| {
            while rx.recv().await.is_ok() {
                let alive = this
                    .update(cx, |shell, cx| {
                        shell.poll_custom_panel_runtime(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    pub(super) fn poll_custom_panel_runtime(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.custom_panel_engine.clone() else {
            return;
        };
        let events = engine.drain_events();
        if events.is_empty() {
            return;
        }

        let mut changed = false;
        let mut needs_camera = false;
        for ev in events {
            match ev {
                CustomPanelEvent::Hydrated(hydration) => {
                    self.state.apply_custom_panels_hydration(hydration);
                    changed = true;
                }
                CustomPanelEvent::Snapshot(snapshot) => {
                    let pid = PanelId(snapshot.panel_id);
                    let prev_gen = self
                        .state
                        .store
                        .custom_snapshots
                        .get(&snapshot.panel_id)
                        .map(|s| s.generation);
                    if self.active_form_field.as_ref().is_some_and(|(p, _)| *p == pid)
                        && (prev_gen.is_some_and(|g| g != snapshot.generation)
                            || self.active_custom_input_gen != Some(snapshot.generation))
                    {
                        self.active_form_field = None;
                        self.active_custom_input_gen = None;
                    }
                    self.state.apply_custom_panel_snapshot(snapshot);
                    changed = true;
                }
                CustomPanelEvent::Unmounted { panel_id } => {
                    let pid = PanelId(panel_id);
                    if self.active_form_field.as_ref().is_some_and(|(p, _)| *p == pid) {
                        self.active_form_field = None;
                        self.active_custom_input_gen = None;
                    }
                    self.state.apply_custom_panel_unmounted(panel_id);
                    changed = true;
                }
                CustomPanelEvent::PanelNav {
                    panel_id,
                    kind,
                    arg,
                    label,
                    placement,
                } => {
                    self.state
                        .apply_custom_panel_nav(PanelId(panel_id), &kind, &arg, &label, &placement);
                    needs_camera = true;
                    changed = true;
                }
                CustomPanelEvent::ExecuteCoreAction {
                    request_id,
                    panel_id,
                    action_name,
                    input_json,
                } => {
                    if action_name.starts_with("notes.") {
                        if action_name == "notes.permanent_delete" {
                            engine.dispatch_effect(
                                None,
                                superapp_core::Effect::CustomPanelCoreActionResult {
                                    request_id,
                                    ok: false,
                                    output_json: r#"{"error":"notes.permanent_delete requires user approval and cannot be called directly by a custom panel"}"#.into(),
                                },
                            );
                        } else if let Some(notes_eng) = self.notes_engine.clone() {
                            let cp_eng = engine.clone();
                            let act = action_name.clone();
                            let raw_input = input_json.clone();
                            cx.background_executor()
                                .spawn(async move {
                                    let outcome = notes_eng
                                        .execute_agent_tool_json(act, &raw_input, None)
                                        .await;
                                    if outcome.ok {
                                        cp_eng.notify_table_slice_changed(
                                            superapp_core::NOTES_REACTIVE_TABLES,
                                        );
                                    }
                                    cp_eng.dispatch_effect(
                                        None,
                                        superapp_core::Effect::CustomPanelCoreActionResult {
                                            request_id,
                                            ok: outcome.ok,
                                            output_json: outcome.output_json,
                                        },
                                    );
                                })
                                .detach();
                        } else {
                            engine.dispatch_effect(
                                None,
                                superapp_core::Effect::CustomPanelCoreActionResult {
                                    request_id,
                                    ok: false,
                                    output_json: r#"{"error":"Notes engine is not running"}"#.into(),
                                },
                            );
                        }
                    } else if action_name.starts_with("rss.") {
                        let spec = superapp_core::default_registry().action(&action_name);
                        let is_allowed = spec
                            .is_some_and(|s| s.gate == superapp_core::ActionGate::AutoRun);
                        if !is_allowed {
                            let reason = if spec.is_none() {
                                format!("Unknown action '{action_name}'")
                            } else {
                                format!(
                                    "Action '{action_name}' requires interactive user approval and cannot be auto-run from a custom panel"
                                )
                            };
                            engine.dispatch_effect(
                                None,
                                superapp_core::Effect::CustomPanelCoreActionResult {
                                    request_id,
                                    ok: false,
                                    output_json: reason,
                                },
                            );
                        } else if let Some(rss) = self.rss_engine.clone() {
                            let cp_eng = engine.clone();
                            let act_name = action_name.clone();
                            let parsed_input = serde_json::from_str::<serde_json::Value>(&input_json)
                                .unwrap_or_else(|_| serde_json::json!({}));
                            cx.background_executor()
                                .spawn(async move {
                                    let (ok, output_json) =
                                        match rss.execute_agent_action_blocking(&act_name, parsed_input) {
                                            Ok(v) => (true, v.to_string()),
                                            Err(e) => (false, e),
                                        };
                                    if ok {
                                        cp_eng.notify_table_slice_changed(
                                            superapp_core::RSS_REACTIVE_TABLES,
                                        );
                                    }
                                    cp_eng.dispatch_effect(
                                        None,
                                        superapp_core::Effect::CustomPanelCoreActionResult {
                                            request_id,
                                            ok,
                                            output_json,
                                        },
                                    );
                                })
                                .detach();
                        } else {
                            engine.dispatch_effect(
                                None,
                                superapp_core::Effect::CustomPanelCoreActionResult {
                                    request_id,
                                    ok: false,
                                    output_json: "RSS engine is not running".into(),
                                },
                            );
                        }
                    } else {
                        if let Some(saved_draft) = self.state.execute_custom_panel_core_action(
                            request_id,
                            PanelId(panel_id),
                            &action_name,
                            &input_json,
                        ) && let Ok(mail_db) = superapp_mail::MailDb::open(engine.db_path())
                        {
                            let _ = mail_db.upsert_draft(&saved_draft);
                            engine.notify_table_slice_changed(&["drafts", "threads"]);
                        }
                        needs_camera = true;
                        changed = true;
                    }
                }
                CustomPanelEvent::RunAi {
                    request_id,
                    panel_id,
                    generation,
                    slug,
                    title,
                    transient,
                    from_user_gesture,
                    request,
                    ..
                } => {
                    if let Some(agent_eng) = self.agent_engine.clone() {
                        let links = superapp_core::extract_superapp_panel_links(&request.prompt);
                        if links.iter().any(|k| k.kind == "terminal.session") {
                            self.refresh_all_terminal_context_excerpts();
                        }
                        let pills = self.state.capture_panel_ai_pills(&request.prompt);
                        let cp_eng = engine.clone();
                        agent_eng.run_panel_ai(
                            superapp_agents::PanelAiRunRequest {
                                panel_id,
                                generation,
                                slug,
                                title,
                                transient,
                                from_user_gesture,
                                request,
                                pills,
                            },
                            move |outcome| {
                                cp_eng.resolve_ai_request(request_id, outcome);
                            },
                        );
                    } else {
                        engine.resolve_ai_request(
                            request_id,
                            superapp_core::CustomPanelAiOutcome::err(
                                "engine_unavailable",
                                "Agent engine is not running",
                            ),
                        );
                    }
                }
                CustomPanelEvent::CancelPanelAi {
                    panel_id,
                    generation,
                } => {
                    if let Some(ref agent_eng) = self.agent_engine {
                        agent_eng.cancel_panel_ai(panel_id, generation);
                    }
                }
                CustomPanelEvent::Audit {
                    slug,
                    op,
                    detail,
                    ok,
                } => {
                    self.state.apply_custom_panel_audit(slug, op, detail, ok);
                    changed = true;
                }
                CustomPanelEvent::CloseSlug { slug } => {
                    self.state.close_custom_panels_by_slug(&slug);
                    needs_camera = true;
                    changed = true;
                }
                CustomPanelEvent::EffectOutcome {
                    effect_id,
                    ok,
                    message,
                } => {
                    self.state
                        .apply_custom_panel_effect_outcome(effect_id, ok, message);
                    changed = true;
                }
            }
        }

        if needs_camera {
            self.animate_camera_to_focus();
        }
        if changed {
            self.sync_open_custom_panels();
            self.flush_effects(cx);
            self.notify_state_changed(cx);
        }
    }

    pub(super) fn sync_open_custom_panels(&mut self) {
        let Some(ref engine) = self.custom_panel_engine else {
            return;
        };
        let mounts = self.state.open_custom_panel_mounts("macos", "desktop");
        if mounts != self.last_custom_panel_mounts {
            self.last_custom_panel_mounts = mounts.clone();
            engine.sync_mounts(mounts);
        }
    }
}
