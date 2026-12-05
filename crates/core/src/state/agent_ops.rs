//! Live Agents state-machine operations: hydration, streaming tail updates, inspectable panel
//! context pills (`⇧⌘A`, `⌘I → ⌘V` paste detection, `⌘P` open-panel picker), approval resolution,
//! and synchronous `CoreShell` tool action execution (`panels.*`, `system.effects_recent`, `mail.*`).

use serde_json::{Value, json};

use crate::agent_model::{
    AgentCallStatus, AgentHydration, AgentSendPill, AgentStreamTail, ContextPillRef,
    DEFAULT_AGENT_MODEL, FrozenContextPill, InspectedContext, PanelPickerOption,
    mail_draft_fingerprint,
};
use crate::apps::PanelState;
use crate::apps::agents::parse_chat_id;
use crate::apps::mail::{allocate_unique_draft_id, remove_draft_optimistically};
use crate::effects::{Effect, EffectStatus};
use crate::mail_model::{
    DraftLifecycle, MailDraftRecord, MailFolder, QuotedKind, QuotedRichContent,
};
use crate::panel::{PanelId, PanelKey, parse_panel_context_header};
use crate::ui::{DocMode, NavTarget, Tone};

use super::{GlobalAlertAction, OverlayMode, ShellState};

impl ShellState {
    // -------------------------------------------------------------------------
    // Hydration, Streaming & Lifecycle
    // -------------------------------------------------------------------------

    pub fn apply_agent_hydration(&mut self, hydration: AgentHydration) {
        // Preserve any live streaming tail on chats that are still actively streaming.
        let mut prev_tails: std::collections::HashMap<String, AgentStreamTail> =
            std::collections::HashMap::new();
        for old in &self.store.agents.chat_details {
            if let Some(ref tail) = old.stream_tail {
                prev_tails.insert(old.summary.id.clone(), tail.clone());
            }
        }
        let mut hydration = hydration;
        for d in &mut hydration.chat_details {
            if d.active_status == crate::agent_model::AgentRunStatus::Streaming
                && let Some(tail) = prev_tails.remove(&d.summary.id)
                && d.active_run_id.as_deref() == Some(tail.run_id.as_str())
            {
                d.stream_tail = Some(tail);
            }
        }

        let default_model = if hydration.default_model.is_empty() {
            DEFAULT_AGENT_MODEL.to_string()
        } else {
            hydration.default_model.clone()
        };
        let settings_changed = hydration.settings_status != self.store.agents.settings_status;
        let was_live = self.store.agents_live_mode;
        self.store.agents_live_mode = true;
        self.store.agents = hydration;

        // Reconcile optimistic approval guards once authoritative hydration lands.
        self.pending_approval_calls.retain(|call_id, _| {
            self.store.agents.chat_details.iter().any(|d| {
                d.turns.iter().any(|t| {
                    t.calls
                        .iter()
                        .any(|c| c.id == *call_id && c.status == AgentCallStatus::AwaitingApproval)
                })
            }) || self
                .store
                .agents
                .panel_approvals
                .iter()
                .any(|p| p.call_id == *call_id)
        });
        // Hide any panel approvals already optimistically resolved on this device.
        self.store
            .agents
            .panel_approvals
            .retain(|p| !self.pending_approval_calls.contains_key(&p.call_id));
        self.reconcile_panel_approval_alerts();
        // Re-apply any still-pending optimistic approval flips over older hydrations that raced ahead.
        for d in &mut self.store.agents.chat_details {
            for t in &mut d.turns {
                for c in &mut t.calls {
                    if let Some(&allow) = self.pending_approval_calls.get(&c.id)
                        && c.status == AgentCallStatus::AwaitingApproval
                    {
                        if c.allow_enabled {
                            c.status = if allow {
                                AgentCallStatus::Running
                            } else {
                                AgentCallStatus::Refused
                            };
                        } else if !allow {
                            c.remote_decision_note = Some("Refusal requested…".into());
                        }
                    }
                }
            }
        }
        // Only clear `pending_agent_sends` for panels whose chat is now demonstrably live (or closed),
        // NEVER clearing an in-flight blank `new` chat send because an unrelated chat hydrated!
        self.pending_agent_sends.retain(|&pid, _| {
            let Some(panel) = self.panels.get(&pid) else {
                return false;
            };
            let PanelState::AgentConversation { session_id, .. } = &panel.state else {
                return false;
            };
            match parse_chat_id(session_id) {
                // Blank `new` chat waits for its own `ChatCreated` or matching `EffectOutcome`.
                None => true,
                Some(cid) => {
                    // Clear once hydration reflects the live run for this chat.
                    !self
                        .store
                        .agents
                        .chat_details
                        .iter()
                        .any(|d| d.summary.id == cid && d.active_status.is_live())
                }
            }
        });

        let first_live_chat_arg = self
            .store
            .agents
            .chats
            .iter()
            .find(|c| c.panel_origin_slug.is_none())
            .map(|c| format!("chat:{}", c.id))
            .unwrap_or_else(|| "new".into());

        // Unlock settings forms only when settings status actually updated, replace seeded demo
        // session on first live hydration, and sync per-chat model selection.
        for panel in self.panels.values_mut() {
            match &mut panel.state {
                PanelState::AgentSettings { submitted, .. } => {
                    if settings_changed {
                        *submitted = false;
                    }
                }
                PanelState::AgentConversation {
                    session_id, model, ..
                } => {
                    if !was_live && *session_id == "ag-layout" {
                        *session_id = first_live_chat_arg.clone();
                        panel.key = PanelKey::new("agent.session", first_live_chat_arg.clone());
                    }
                    if let Some(cid) = parse_chat_id(session_id) {
                        if let Some(chat) = self.store.agents.chats.iter().find(|c| c.id == cid) {
                            *model = chat.model.clone();
                        }
                    } else if model.is_empty() {
                        *model = default_model.clone();
                    }
                }
                _ => {}
            }
        }
    }

    pub fn apply_agent_chat_created(&mut self, panel_id: PanelId, chat_id: String) {
        self.pending_agent_sends.remove(&panel_id);
        let new_arg = format!("chat:{chat_id}");
        if let Some(panel) = self.panels.get_mut(&panel_id) {
            panel.key = PanelKey::new("agent.session", new_arg.clone());
            if let PanelState::AgentConversation { session_id, .. } = &mut panel.state {
                *session_id = new_arg;
            }
        }
    }

    pub fn apply_agent_stream_delta(&mut self, chat_id: &str, tail: AgentStreamTail) -> bool {
        if let Some(detail) = self
            .store
            .agents
            .chat_details
            .iter_mut()
            .find(|d| d.summary.id == chat_id)
        {
            detail.stream_tail = Some(tail);
            true
        } else {
            false
        }
    }

    pub fn apply_agent_effect_outcome(
        &mut self,
        effect_id: Option<u64>,
        ok: bool,
        message: String,
    ) {
        if let Some(eid) = effect_id {
            self.pending_agent_sends.retain(|_, &mut v| v != eid);
        }
        for panel in self.panels.values_mut() {
            if let PanelState::AgentSettings { submitted, .. } = &mut panel.state {
                *submitted = false;
            }
        }
        if ok {
            if let Some(eid) = effect_id {
                self.effects.mark_applied(eid);
            }
            return;
        }
        if let Some(eid) = effect_id {
            self.effects.mark_failed(eid, message.clone());
        }
        let short_msg: String = message.chars().take(72).collect();
        self.push_global_alert(
            short_msg,
            Tone::Alert,
            "Inspect",
            GlobalAlertAction::OpenEffects {
                focus_effect_id: effect_id,
            },
            effect_id,
        );
    }

    /// Returns all currently open live agent chat IDs so `AgentEngine` hydrates their full transcripts.
    pub fn open_agent_chat_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .panels
            .values()
            .filter_map(|p| match &p.state {
                PanelState::AgentConversation { session_id, .. } => {
                    parse_chat_id(session_id).map(str::to_string)
                }
                _ => None,
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    // -------------------------------------------------------------------------
    // Panel Context Pills (`⇧⌘A`, `⌘I → ⌘V`, `⌘P` Picker, & Inspector)
    // -------------------------------------------------------------------------

    /// Global `⇧⌘A` ("Ask About This Panel"): opens a fresh Agent chat beside the currently
    /// focused panel with that panel attached as a live context pill!
    pub fn start_agent_chat_with_focused_panel(&mut self) -> Option<PanelId> {
        let source_pid = self.focused_panel_id()?;
        // If focused directly on a blank chat already, do nothing.
        if matches!(
            self.panels.get(&source_pid).map(|p| &p.state),
            Some(PanelState::AgentConversation { session_id, .. }) if session_id == "new"
        ) {
            return Some(source_pid);
        }
        let pill = self.make_pill_ref_for_panel(source_pid)?;
        self.open_child_from(
            source_pid,
            NavTarget::new("agent.session", "new", "New Chat"),
            false,
        );
        let chat_pid = self
            .child_panel_of(source_pid)
            .map(|(cid, _)| cid)
            .or_else(|| self.focused_panel_id());
        if let Some(pid) = chat_pid
            && let Some(p) = self.panels.get_mut(&pid)
            && let PanelState::AgentConversation { pills, .. } = &mut p.state
        {
            pills.push(pill);
        }
        chat_pid
    }

    /// Inspects pasted clipboard text inside an `AgentConversation` composer: if its first line is
    /// `superapp-panel: <kind> "<arg>"`, attaches that panel as a context pill and returns `true`
    /// so the caller suppresses dumping raw markdown text into the input box!
    pub fn try_paste_panel_context(&mut self, chat_panel_id: PanelId, clipboard_text: &str) -> bool {
        let Some(key) = parse_panel_context_header(clipboard_text) else {
            return false;
        };
        self.attach_panel_pill_by_key(chat_panel_id, key)
    }

    pub fn attach_panel_pill_by_key(&mut self, chat_panel_id: PanelId, key: PanelKey) -> bool {
        let pill = self.make_pill_ref_for_key(&key);
        if let Some(panel) = self.panels.get_mut(&chat_panel_id)
            && let PanelState::AgentConversation {
                pills,
                picker_open,
                picker_query,
                picker_selected,
                ..
            } = &mut panel.state
        {
            if !pills.iter().any(|existing| existing.key == pill.key) {
                pills.push(pill);
            }
            *picker_open = false;
            picker_query.clear();
            *picker_selected = 0;
            return true;
        }
        false
    }

    pub fn remove_composer_pill(&mut self, chat_panel_id: PanelId, index: usize) -> bool {
        if let Some(panel) = self.panels.get_mut(&chat_panel_id)
            && let PanelState::AgentConversation { pills, .. } = &mut panel.state
            && index < pills.len()
        {
            pills.remove(index);
            return true;
        }
        false
    }

    pub fn toggle_composer_picker(&mut self, chat_panel_id: PanelId, open: Option<bool>) -> bool {
        if let Some(panel) = self.panels.get_mut(&chat_panel_id)
            && let PanelState::AgentConversation {
                picker_open,
                picker_query,
                picker_selected,
                ..
            } = &mut panel.state
        {
            let next = open.unwrap_or(!*picker_open);
            *picker_open = next;
            if !next {
                picker_query.clear();
            }
            *picker_selected = 0;
            return true;
        }
        false
    }

    pub fn set_composer_picker_query(&mut self, chat_panel_id: PanelId, query: String) -> bool {
        if let Some(panel) = self.panels.get_mut(&chat_panel_id)
            && let PanelState::AgentConversation {
                picker_query,
                picker_selected,
                ..
            } = &mut panel.state
        {
            *picker_query = query;
            *picker_selected = 0;
            return true;
        }
        false
    }

    pub fn step_composer_picker(&mut self, chat_panel_id: PanelId, delta: isize) -> bool {
        let (pills, query, cur) = match self.panels.get(&chat_panel_id).map(|p| &p.state) {
            Some(PanelState::AgentConversation {
                pills,
                picker_open: true,
                picker_query,
                picker_selected,
                ..
            }) => (pills.clone(), picker_query.clone(), *picker_selected),
            _ => return false,
        };
        let opts = self.open_panel_picker_options(chat_panel_id, &pills, &query);
        if opts.is_empty() {
            return false;
        }
        let next = (cur as isize + delta).clamp(0, opts.len().saturating_sub(1) as isize) as usize;
        if let Some(panel) = self.panels.get_mut(&chat_panel_id)
            && let PanelState::AgentConversation {
                picker_selected, ..
            } = &mut panel.state
        {
            *picker_selected = next;
            return true;
        }
        false
    }

    pub fn confirm_composer_picker(
        &mut self,
        chat_panel_id: PanelId,
        index_override: Option<usize>,
    ) -> bool {
        let (pills, query, selected) = match self.panels.get(&chat_panel_id).map(|p| &p.state) {
            Some(PanelState::AgentConversation {
                pills,
                picker_open: true,
                picker_query,
                picker_selected,
                ..
            }) => (
                pills.clone(),
                picker_query.clone(),
                index_override.unwrap_or(*picker_selected),
            ),
            _ => return false,
        };
        let opts = self.open_panel_picker_options(chat_panel_id, &pills, &query);
        let Some(chosen) = opts.get(selected) else {
            return self.toggle_composer_picker(chat_panel_id, Some(false));
        };
        self.attach_panel_pill_by_key(chat_panel_id, chosen.key.clone())
    }

    /// Lists all open panels across every Locus (Main + Sidebar) excluding `exclude_panel`,
    /// ranked prefix-match first then substring match.
    pub fn open_panel_picker_options(
        &self,
        exclude_panel: PanelId,
        attached: &[ContextPillRef],
        query: &str,
    ) -> Vec<PanelPickerOption> {
        let q = query.trim().to_ascii_lowercase();
        let mut prefix_hits = Vec::new();
        let mut contains_hits = Vec::new();

        for (l_idx, locus) in self.loci.iter().enumerate() {
            let mut push_pid = |pid: PanelId, zone: &str| {
                if pid == exclude_panel {
                    return;
                }
                let Some(panel) = self.panels.get(&pid) else {
                    return;
                };
                let title = panel.title(&self.store, &self.effects);
                let kind_label = self.panel_app_name(pid);
                let title_lc = title.to_ascii_lowercase();
                let kind_lc = panel.key.kind.to_ascii_lowercase();
                let loc = if zone == "sidebar" {
                    format!("Locus {} (sidebar)", l_idx + 1)
                } else {
                    format!("Locus {}", l_idx + 1)
                };
                let opt = PanelPickerOption {
                    panel_id: pid.0,
                    key: panel.key.clone(),
                    title,
                    kind_label,
                    location_label: loc,
                    already_attached: attached.iter().any(|p| p.key == panel.key),
                };
                if q.is_empty() || title_lc.starts_with(&q) || kind_lc.starts_with(&q) {
                    prefix_hits.push(opt);
                } else if title_lc.contains(&q) || kind_lc.contains(&q) {
                    contains_hits.push(opt);
                }
            };

            for &pid in &locus.main.panels {
                push_pid(pid, "main");
            }
            for sh in &locus.sidebar {
                for &pid in &sh.panels {
                    push_pid(pid, "sidebar");
                }
            }
        }
        prefix_hits.extend(contains_hits);
        prefix_hits
    }

    /// Opens the Context Inspector overlay showing the live rendered context of a composer pill.
    pub fn inspect_live_pill_context(&mut self, key: &PanelKey) {
        if let Some(pid) = self.find_panel_id_by_key(key)
            && let Some(ctx) = self.build_panel_context(pid)
        {
            let md = ctx.to_markdown();
            self.inspected_context = Some(InspectedContext {
                source_label: "LIVE COMPOSER PILL".into(),
                is_frozen: false,
                key: ctx.key,
                kind_label: ctx.kind_label,
                title: ctx.title,
                about: ctx.about,
                rendered_markdown: md,
                sql_queries: ctx.sql_queries,
                can_jump_to_panel: true,
            });
            self.overlay = OverlayMode::ContextInspector;
            self.reconcile_panel_approval_alerts();
            return;
        }
        let pill = self.make_pill_ref_for_key(key);
        let fallback_md = format!(
            "{}\n\n# Panel Context: {}\n\nThis panel is not currently open; it will re-read its identity on send (or click Go to Panel to reopen it).",
            crate::panel::format_panel_context_header(&pill.key),
            pill.title
        );
        self.inspected_context = Some(InspectedContext {
            source_label: "LIVE COMPOSER PILL (CLOSED)".into(),
            is_frozen: false,
            key: pill.key,
            kind_label: pill.kind_label,
            title: pill.title,
            about: "Panel is currently closed.".into(),
            rendered_markdown: fallback_md,
            sql_queries: Vec::new(),
            can_jump_to_panel: true,
        });
        self.overlay = OverlayMode::ContextInspector;
        self.reconcile_panel_approval_alerts();
    }

    /// Updates the currently open Context Inspector's rendered markdown payload (used by Desktop
    /// and Android hosts to show the exact live `<panel>` SQL snapshot before Send).
    pub fn set_inspected_context_markdown(&mut self, rendered_markdown: String) {
        if let Some(ref mut ctx) = self.inspected_context {
            ctx.rendered_markdown = rendered_markdown;
        }
    }

    /// Opens the Context Inspector overlay showing the exact frozen snapshot sent with a past turn.
    pub fn inspect_frozen_pill_context(&mut self, pill: FrozenContextPill) {
        self.inspected_context = Some(InspectedContext {
            source_label: "FROZEN SENT CONTEXT".into(),
            is_frozen: true,
            key: pill.key,
            kind_label: "Context Snapshot".into(),
            title: pill.title,
            about: pill.about,
            rendered_markdown: pill.rendered_markdown,
            sql_queries: pill.sql_queries,
            can_jump_to_panel: true,
        });
        self.overlay = OverlayMode::ContextInspector;
        self.reconcile_panel_approval_alerts();
    }

    /// Returns the active Context Inspector payload (custom pill inspection takes priority over
    /// default `⇧⌘I` focused panel inspection).
    pub fn active_inspected_context(&self) -> Option<InspectedContext> {
        if let Some(ref custom) = self.inspected_context {
            return Some(custom.clone());
        }
        let ctx = self.focused_context()?;
        let md = ctx.to_markdown();
        Some(InspectedContext {
            source_label: "PANEL CONTEXT".into(),
            is_frozen: false,
            key: ctx.key,
            kind_label: ctx.kind_label,
            title: ctx.title,
            about: ctx.about,
            rendered_markdown: md,
            sql_queries: ctx.sql_queries,
            can_jump_to_panel: false,
        })
    }

    /// Jumps straight to the panel shown in the Context Inspector (focusing if already open, or
    /// opening in a sibling child / new Locus if closed).
    pub fn jump_to_inspected_panel(&mut self) -> bool {
        let Some(key) = self.inspected_context.as_ref().map(|c| c.key.clone()) else {
            return false;
        };
        self.overlay = OverlayMode::None;
        self.inspected_context = None;
        if let Some(pid) = self.find_panel_id_by_key(&key) {
            self.focus_panel(pid);
            return true;
        }
        if let Some(fid) = self.focused_panel_id() {
            let title = self.make_pill_ref_for_key(&key).title;
            self.open_child_from(fid, NavTarget::new(key.kind, key.arg, title), false);
            return true;
        }
        self.launch_into_new_locus(key);
        true
    }

    // -------------------------------------------------------------------------
    // Chat Composer Send, Model Switch, Turn/Call Toggles & Approvals
    // -------------------------------------------------------------------------

    pub fn send_agent_composer(&mut self, panel_id: PanelId) -> bool {
        let (chat_id, model, text, pills) = match self.panels.get(&panel_id).map(|p| &p.state) {
            Some(PanelState::AgentConversation {
                session_id,
                draft_input,
                model,
                pills,
                ..
            }) => {
                let txt = draft_input.current().trim().to_string();
                if txt.is_empty() {
                    return false;
                }
                (
                    parse_chat_id(session_id).map(str::to_string),
                    model.clone(),
                    txt,
                    pills.clone(),
                )
            }
            _ => return false,
        };

        // Block double-send while a send is in-flight or a run is already streaming/active on this chat.
        if self.pending_agent_sends.contains_key(&panel_id) {
            return false;
        }
        if let Some(ref cid) = chat_id
            && self
                .store
                .agents
                .chat_details
                .iter()
                .any(|d| d.summary.id == *cid && d.active_status.is_live())
        {
            return false;
        }

        let send_pills: Vec<AgentSendPill> = pills
            .iter()
            .map(|p| self.capture_send_pill(&p.key))
            .collect();

        // Clear composer text & pills optimistically.
        if let Some(panel) = self.panels.get_mut(&panel_id)
            && let PanelState::AgentConversation {
                draft_input,
                pills,
                picker_open,
                picker_query,
                ..
            } = &mut panel.state
        {
            draft_input.commit(String::new());
            pills.clear();
            *picker_open = false;
            picker_query.clear();
        }

        let eid = self.effects.push(Effect::AgentSendMessage {
            panel_id: panel_id.0,
            chat_id,
            model,
            text,
            pills: send_pills,
        });
        self.pending_agent_sends.insert(panel_id, eid);
        true
    }

    pub fn set_agent_chat_model(&mut self, panel_id: PanelId, model_id: String) -> bool {
        let chat_id = match self.panels.get_mut(&panel_id).map(|p| &mut p.state) {
            Some(PanelState::AgentConversation {
                session_id, model, ..
            }) => {
                *model = model_id.clone();
                parse_chat_id(session_id).map(str::to_string)
            }
            _ => return false,
        };
        if let Some(cid) = chat_id {
            if let Some(c) = self.store.agents.chats.iter_mut().find(|c| c.id == cid) {
                c.model = model_id.clone();
            }
            if let Some(d) = self
                .store
                .agents
                .chat_details
                .iter_mut()
                .find(|d| d.summary.id == cid)
            {
                d.summary.model = model_id.clone();
            }
            self.effects.push(Effect::AgentSetChatModel {
                chat_id: cid,
                model: model_id,
            });
        }
        true
    }

    pub fn toggle_agent_thinking(&mut self, panel_id: PanelId, turn_id: &str) -> bool {
        if let Some(panel) = self.panels.get_mut(&panel_id)
            && let PanelState::AgentConversation {
                expanded_thinking, ..
            } = &mut panel.state
        {
            if !expanded_thinking.remove(turn_id) {
                expanded_thinking.insert(turn_id.to_string());
            }
            return true;
        }
        false
    }

    pub fn toggle_agent_call_card(&mut self, panel_id: PanelId, call_id: &str) -> bool {
        if let Some(panel) = self.panels.get_mut(&panel_id)
            && let PanelState::AgentConversation { expanded_calls, .. } = &mut panel.state
        {
            if !expanded_calls.remove(call_id) {
                expanded_calls.insert(call_id.to_string());
            }
            return true;
        }
        false
    }

    pub fn resolve_agent_approval(
        &mut self,
        chat_id: String,
        run_id: String,
        call_id: String,
        allow: bool,
    ) {
        // Optimistic dedupe + immediate UI status flip so double-clicks or Allow->Refuse clicks
        // cannot fire twice before the next hydration round-trip.
        if self.pending_approval_calls.contains_key(&call_id) {
            return;
        }
        let mut allow_enabled = true;
        if let Some(detail) = self
            .store
            .agents
            .chat_details
            .iter()
            .find(|d| d.summary.id == chat_id)
        {
            for turn in &detail.turns {
                for c in &turn.calls {
                    if c.id == call_id {
                        allow_enabled = c.allow_enabled;
                    }
                }
            }
        } else if let Some(pa) = self
            .store
            .agents
            .panel_approvals
            .iter()
            .find(|p| p.call_id == call_id)
        {
            allow_enabled = pa.allow_enabled;
        }
        // Single-owner-per-run law: never dispatch Allow from a non-origin device!
        if allow && !allow_enabled {
            return;
        }
        self.pending_approval_calls.insert(call_id.clone(), allow);
        self.store
            .agents
            .panel_approvals
            .retain(|p| p.call_id != call_id);
        self.global_alerts.retain(|a| {
            !matches!(
                &a.action,
                GlobalAlertAction::FocusPanelOrOpen {
                    call_id: cid, ..
                } if *cid == call_id
            )
        });
        if let Some(detail) = self
            .store
            .agents
            .chat_details
            .iter_mut()
            .find(|d| d.summary.id == chat_id)
        {
            for turn in &mut detail.turns {
                for c in &mut turn.calls {
                    if c.id == call_id && c.status == AgentCallStatus::AwaitingApproval {
                        if c.allow_enabled {
                            c.status = if allow {
                                AgentCallStatus::Running
                            } else {
                                AgentCallStatus::Refused
                            };
                        } else {
                            c.remote_decision_note = Some("Refusal requested…".into());
                        }
                    }
                }
            }
        }
        self.effects.push(Effect::AgentResolveApproval {
            chat_id,
            run_id,
            call_id,
            allow,
        });
    }

    /// Reconciles `GlobalAlert` banners for pending custom-panel AI approvals whenever focus,
    /// active Locus, Overview, overlay visibility, panel lifetime, or agent hydration changes.
    /// Fast O(1) no-op when no panel approvals or panel-approval alerts are active.
    pub fn reconcile_panel_approval_alerts(&mut self) {
        let has_panel_alert = self.global_alerts.iter().any(|a| {
            matches!(a.action, GlobalAlertAction::FocusPanelOrOpen { .. })
        });
        if self.store.agents.panel_approvals.is_empty() && !has_panel_alert {
            self.dismissed_panel_approval_alerts.clear();
            return;
        }
        let active_approval_ids: std::collections::HashSet<String> = self
            .store
            .agents
            .panel_approvals
            .iter()
            .filter(|p| self.panels.contains_key(&PanelId(p.panel_id)))
            .map(|p| p.call_id.clone())
            .collect();
        self.dismissed_panel_approval_alerts
            .retain(|cid| active_approval_ids.contains(cid));

        let focused_pid = self.focused_panel_id().map(|p| p.0);
        let stage_obscured = self.overview_open || self.overlay != OverlayMode::None;
        self.global_alerts.retain(|a| match &a.action {
            GlobalAlertAction::FocusPanelOrOpen {
                panel_id, call_id, ..
            } => {
                active_approval_ids.contains(call_id)
                    && !self.dismissed_panel_approval_alerts.contains(call_id)
                    && (stage_obscured || focused_pid != Some(*panel_id))
            }
            _ => true,
        });
        let pending_alerts: Vec<(u64, String, String, String, String, Tone)> = self
            .store
            .agents
            .panel_approvals
            .iter()
            .filter(|p| {
                self.panels.contains_key(&PanelId(p.panel_id))
                    && !self.dismissed_panel_approval_alerts.contains(&p.call_id)
                    && (stage_obscured || focused_pid != Some(p.panel_id))
                    && !self.global_alerts.iter().any(|a| {
                        matches!(
                            &a.action,
                            GlobalAlertAction::FocusPanelOrOpen { call_id, .. }
                                if call_id == &p.call_id
                        )
                    })
            })
            .map(|p| {
                let title = if p.panel_title.trim().is_empty() {
                    format!("custom.{}", p.panel_slug)
                } else {
                    p.panel_title.clone()
                };
                let msg = format!("{title} AI wants to run {}", p.action_name);
                let tone = if p.action_name.contains("delete")
                    || p.action_name.contains("send")
                    || p.action_name.contains("exec")
                {
                    Tone::Alert
                } else {
                    Tone::Strong
                };
                (
                    p.panel_id,
                    p.call_id.clone(),
                    p.chat_id.clone(),
                    title,
                    msg,
                    tone,
                )
            })
            .collect();
        for (panel_id, call_id, chat_id, title, msg, tone) in pending_alerts {
            self.push_global_alert(
                msg,
                tone,
                "Review",
                GlobalAlertAction::FocusPanelOrOpen {
                    panel_id,
                    call_id,
                    target: NavTarget::new(
                        "agent.session",
                        format!("chat:{chat_id}"),
                        format!("AI · {title}"),
                    ),
                },
                None,
            );
        }
    }

    // -------------------------------------------------------------------------
    // Synchronous `CoreShell` Agent Action Execution (`panels.*`, `system.*`, `mail.*`)
    // -------------------------------------------------------------------------

    /// Executes an agent-invoked `CoreShell` action on `ShellState` using the exact same domain
    /// code paths as user actions, and emits `Effect::AgentCoreActionResult` back to `AgentEngine`
    /// (carrying `draft_to_persist` so `AgentEngine` persists Mail drafts off the UI thread!).
    pub fn execute_agent_core_action(
        &mut self,
        chat_id: &str,
        call_id: String,
        action_name: &str,
        input_json: &str,
    ) -> Option<MailDraftRecord> {
        let input: Value = serde_json::from_str(input_json).unwrap_or_else(|_| json!({}));
        let chat_arg = format!("chat:{chat_id}");
        let chat_pid = self
            .panels
            .iter()
            .find_map(|(&pid, p)| {
                (p.key.kind == "agent.session" && p.key.arg == chat_arg).then_some(pid)
            })
            .or_else(|| self.focused_panel_id());
        let (ok, output_val, summary_label, saved_draft) =
            match self.dispatch_core_action_inner(chat_pid, action_name, &input) {
                Ok((val, label, draft)) => (true, val, label, draft),
                Err(err) => (
                    false,
                    json!({ "error": err }),
                    format!("{action_name} failed"),
                    None,
                ),
            };
        let cal_persist = if ok
            && matches!(
                action_name,
                "calendar.create_draft"
                    | "calendar.update_draft"
                    | "calendar.apply_availability_slot"
            ) {
            output_val
                .get("draft_id")
                .and_then(Value::as_str)
                .and_then(|did| {
                    self.store
                        .calendar
                        .drafts
                        .iter()
                        .find(|d| d.id == did)
                        .cloned()
                        .map(Box::new)
                })
        } else {
            None
        };
        let cal_discard = if ok && action_name == "calendar.discard_draft" {
            output_val
                .get("draft_id")
                .and_then(Value::as_str)
                .map(|s| s.to_string())
        } else {
            None
        };
        let output_json = serde_json::to_string(&output_val).unwrap_or_else(|_| "{}".into());
        self.effects.push(Effect::AgentCoreActionResult {
            call_id,
            ok,
            output_json,
            summary_label,
            draft_to_persist: saved_draft.clone().map(Box::new),
            calendar_draft_to_persist: cal_persist,
            calendar_draft_to_discard: cal_discard,
        });
        saved_draft
    }

    /// Fire-and-forget `panels.open` triggered alongside a background tool (such as
    /// `custom_panels.create` or `custom_panels.open_transient`) without emitting an
    /// `AgentCoreActionResult`.
    pub fn open_panel_from_agent(&mut self, chat_id: &str, input_json: &str) {
        let input: Value = serde_json::from_str(input_json).unwrap_or_else(|_| json!({}));
        if let Some(kind) = input.get("kind").and_then(Value::as_str)
            && crate::custom_panel_model::is_transient_custom_panel_kind(kind)
        {
            let arg = input.get("arg").and_then(Value::as_str).unwrap_or("");
            let key = PanelKey::new(kind, arg);
            // If this transient panel is already open (e.g. agent hot-updated it with the same
            // slug), keep the existing instance in place instead of spawning a duplicate.
            if self.find_existing_by_key(&key).is_some() {
                return;
            }
        }
        let chat_arg = format!("chat:{chat_id}");
        let chat_pid = self
            .panels
            .iter()
            .find_map(|(&pid, p)| {
                (p.key.kind == "agent.session" && p.key.arg == chat_arg).then_some(pid)
            })
            .or_else(|| self.focused_panel_id());
        if self
            .dispatch_core_action_inner(chat_pid, "panels.open", &input)
            .is_err()
        {
            // If opening as a child was refused (e.g. would replace a running Terminal),
            // safely place the newly created panel in the Sidebar instead of killing the shell.
            let mut sb_input = input;
            if let Some(obj) = sb_input.as_object_mut() {
                obj.insert("placement".into(), json!("sidebar"));
            }
            let _ = self.dispatch_core_action_inner(chat_pid, "panels.open", &sb_input);
        }
    }

    pub(super) fn run_core_action_from_panel(
        &mut self,
        origin_pid: Option<PanelId>,
        action_name: &str,
        input_json: &str,
    ) -> (bool, String, Option<MailDraftRecord>) {
        let input: Value = serde_json::from_str(input_json).unwrap_or_else(|_| json!({}));
        match self.dispatch_core_action_inner(origin_pid, action_name, &input) {
            Ok((val, _, draft)) => (
                true,
                serde_json::to_string(&val).unwrap_or_else(|_| "{}".into()),
                draft,
            ),
            Err(err) => (
                false,
                serde_json::to_string(&json!({ "error": err }))
                    .unwrap_or_else(|_| r#"{"error":"action failed"}"#.into()),
                None,
            ),
        }
    }

    fn dispatch_core_action_inner(
        &mut self,
        chat_pid: Option<PanelId>,
        action_name: &str,
        input: &Value,
    ) -> Result<(Value, String, Option<MailDraftRecord>), String> {

        match action_name {
            "panels.list" => {
                let mut items = Vec::new();
                let focused_pid = self.focused_panel_id();
                for (l_idx, locus) in self.loci.iter().enumerate() {
                    let prev_pid = locus.main.preview_panel();
                    for &pid in &locus.main.panels {
                        if let Some(p) = self.panels.get(&pid) {
                            items.push(json!({
                                "panel_id": pid.0,
                                "kind": p.key.kind,
                                "arg": p.key.arg,
                                "title": p.title(&self.store, &self.effects),
                                "zone": "main",
                                "locus_index": l_idx + 1,
                                "focused": Some(pid) == focused_pid,
                                "is_preview": Some(pid) == prev_pid,
                            }));
                        }
                    }
                    for (s_idx, sh) in locus.sidebar.iter().enumerate() {
                        for &pid in &sh.panels {
                            if let Some(p) = self.panels.get(&pid) {
                                items.push(json!({
                                    "panel_id": pid.0,
                                    "kind": p.key.kind,
                                    "arg": p.key.arg,
                                    "title": p.title(&self.store, &self.effects),
                                    "zone": "sidebar",
                                    "sidebar_index": s_idx + 1,
                                    "locus_index": l_idx + 1,
                                    "focused": Some(pid) == focused_pid,
                                    "is_preview": false,
                                }));
                            }
                        }
                    }
                }
                let count = items.len();
                Ok((
                    json!({ "active_locus": self.active_locus + 1, "panels": items }),
                    format!("Listed {count} open panel(s)"),
                    None,
                ))
            }
            "panels.context" => {
                let pid = if let Some(raw_id) = input.get("panel_id").and_then(Value::as_u64) {
                    Some(PanelId(raw_id))
                } else if let Some(kind) = input.get("kind").and_then(Value::as_str) {
                    let arg = input.get("arg").and_then(Value::as_str).unwrap_or("");
                    self.find_panel_id_by_key(&PanelKey::new(kind, arg))
                } else {
                    self.focused_panel_id()
                };
                let pid = pid.ok_or_else(|| "No matching open panel found".to_string())?;
                let ctx = self
                    .build_panel_context(pid)
                    .ok_or_else(|| format!("Panel #{} is not open", pid.0))?;
                let title = ctx.title.clone();
                Ok((
                    json!({
                        "panel_id": pid.0,
                        "key": ctx.key.display(),
                        "title": ctx.title,
                        "markdown": ctx.to_markdown(),
                    }),
                    format!("Read context · {title}"),
                    None,
                ))
            }
            "panels.open" => {
                let kind = input
                    .get("kind")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing `kind`".to_string())?;
                if kind == "terminal.session" && !self.store.terminal_supported {
                    return Err(
                        "Terminal is desktop-only (macOS) and is not supported on Android.".into(),
                    );
                }
                let arg = input.get("arg").and_then(Value::as_str).unwrap_or("");
                if kind == "terminal.session"
                    && !arg.is_empty()
                    && arg != "new"
                    && !arg.starts_with("new:")
                {
                    return Err(
                        "Cannot bind a duplicate panel to an existing terminal session; use `panels.focus` to focus an open terminal or `terminal.open` to start a new one."
                            .into(),
                    );
                }
                let placement = input
                    .get("placement")
                    .and_then(Value::as_str)
                    .unwrap_or("child");
                // Guard against replacing an open Terminal in the chat's downstream child subtree
                // (prevents bypassing the `panels.close` terminal safety refusal).
                if placement != "new_locus"
                    && placement != "sidebar"
                    && let Some(parent) = chat_pid
                    && self.panel_has_downstream_terminal(parent)
                {
                    return Err(
                        "Refused: opening a child panel here would replace and terminate an open Terminal panel (agents cannot close terminals). Use placement='sidebar' or placement='new_locus' instead."
                            .into(),
                    );
                }
                let focus = input.get("focus").and_then(Value::as_bool).unwrap_or(false);
                let key = PanelKey::new(kind, arg);
                let label = self.make_pill_ref_for_key(&key).title;
                let prev_focus = self.focused_panel_id();

                let opened_pid = match placement {
                    "new_locus" => Some(self.launch_into_new_locus_id(key.clone())),
                    "sidebar" => {
                        self.set_sidebar_open(true);
                        Some(self.launch_into_sidebar_id(key.clone(), focus))
                    }
                    "preview" => {
                        if let Some(parent) = chat_pid {
                            self.open_child_from(
                                parent,
                                NavTarget::new(kind, arg, label.clone()),
                                true,
                            );
                            self.child_panel_of(parent).map(|(cid, _)| cid)
                        } else {
                            Some(self.launch_into_new_locus_id(key.clone()))
                        }
                    }
                    _ => {
                        if let Some(parent) = chat_pid {
                            self.open_child_from(
                                parent,
                                NavTarget::new(kind, arg, label.clone()),
                                !focus,
                            );
                            self.child_panel_of(parent).map(|(cid, _)| cid)
                        } else {
                            Some(self.launch_into_new_locus_id(key.clone()))
                        }
                    }
                };
                if !focus
                    && placement != "sidebar"
                    && placement != "preview"
                    && let Some(pf) = prev_focus
                    && self.panels.contains_key(&pf)
                {
                    self.focus_panel(pf);
                }
                let pid = opened_pid.ok_or_else(|| format!("Failed to open {kind}({arg})"))?;
                Ok((
                    json!({ "opened": true, "panel_id": pid.0, "kind": kind, "arg": arg, "title": label }),
                    format!("Opened {label}"),
                    None,
                ))
            }
            "panels.close" => {
                let raw_id = input
                    .get("panel_id")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "missing `panel_id`".to_string())?;
                let pid = PanelId(raw_id);
                if Some(pid) == chat_pid {
                    return Err("Cannot close the currently running agent chat panel itself.".into());
                }
                if !self.panels.contains_key(&pid) {
                    return Err(format!("Panel #{raw_id} is not open"));
                }
                let has_terminal_in_subtree = self
                    .locate_panel(pid)
                    .and_then(|(l_idx, side, p_idx)| {
                        self.hierarchy_at(l_idx, side).map(|h| {
                            h.panels[p_idx..].iter().any(|desc_id| {
                                self.panels.get(desc_id).is_some_and(|p| {
                                    matches!(p.state, crate::apps::PanelState::Terminal { .. })
                                })
                            })
                        })
                    })
                    .unwrap_or(false);
                if has_terminal_in_subtree {
                    return Err(
                        "Agents cannot close terminal panels (closing terminates the user's running shell)."
                            .into(),
                    );
                }
                let title = self.panel_title(pid);
                self.close_panel(pid);
                Ok((
                    json!({ "closed": true, "panel_id": raw_id }),
                    format!("Closed {title}"),
                    None,
                ))
            }
            "panels.focus" => {
                let raw_id = input
                    .get("panel_id")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "missing `panel_id`".to_string())?;
                let pid = PanelId(raw_id);
                if !self.panels.contains_key(&pid) {
                    return Err(format!("Panel #{raw_id} is not open"));
                }
                let title = self.panel_title(pid);
                self.focus_panel(pid);
                Ok((
                    json!({ "focused": true, "panel_id": raw_id, "title": title }),
                    format!("Focused {title}"),
                    None,
                ))
            }
            "panels.move_to_sidebar" => {
                let raw_id = input
                    .get("panel_id")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "missing `panel_id`".to_string())?;
                let open_sb = input
                    .get("open_sidebar")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let pid = PanelId(raw_id);
                if !self.panels.contains_key(&pid) {
                    return Err(format!("Panel #{raw_id} is not open"));
                }
                let title = self.panel_title(pid);
                let was_open = self.current_locus().sidebar_open;
                if !self.move_panel_to_current_sidebar(pid) {
                    return Err(format!("Could not move panel #{raw_id} to sidebar"));
                }
                if !open_sb
                    && !was_open
                    && !self.is_focus_in_sidebar()
                    && !self.current_locus().main.is_empty()
                {
                    self.current_locus_mut().sidebar_open = false;
                }
                let target_locus = self.active_locus;
                Ok((
                    json!({ "moved": true, "panel_id": raw_id, "locus": target_locus + 1 }),
                    format!("Moved {title} → Sidebar"),
                    None,
                ))
            }
            "terminal.list" => {
                if !self.store.terminal_supported {
                    return Ok((
                        json!({
                            "available": false,
                            "terminals": [],
                            "reason": "Terminal is desktop-only (macOS)",
                        }),
                        "Terminals unavailable on Android".into(),
                        None,
                    ));
                }
                let mut terminals = Vec::new();
                for (l_idx, locus) in self.loci.iter().enumerate() {
                    for (is_main, h) in locus.all_hierarchies() {
                        for &pid in &h.panels {
                            let Some(inst) = self.panels.get(&pid) else {
                                continue;
                            };
                            let crate::apps::PanelState::Terminal {
                                session_id, cwd, ..
                            } = &inst.state
                            else {
                                continue;
                            };
                            let meta = self.store.terminals.get(session_id);
                            let title = meta
                                .map(|m| m.title.clone())
                                .unwrap_or_else(|| "shell".into());
                            let fg = meta
                                .map(|m| m.foreground_command.clone())
                                .unwrap_or_else(|| "shell".into());
                            let dir = meta
                                .map(|m| m.cwd.clone())
                                .or_else(|| cwd.clone())
                                .unwrap_or_else(|| "~".into());
                            let cols = meta.map_or(80, |m| m.cols);
                            let rows = meta.map_or(24, |m| m.rows);
                            let finished = meta.is_some_and(|m| m.finished);
                            let status = meta.and_then(|m| m.status.clone());
                            terminals.push(json!({
                                "panel_id": pid.0,
                                "session_id": session_id,
                                "title": title,
                                "foreground_command": fg,
                                "cwd": dir,
                                "cols": cols,
                                "rows": rows,
                                "running": !finished,
                                "status": status,
                                "locus_index": l_idx + 1,
                                "in_sidebar": !is_main,
                            }));
                        }
                    }
                }
                let count = terminals.len();
                Ok((
                    json!({ "available": true, "terminals": terminals }),
                    format!("Listed {count} open terminal(s)"),
                    None,
                ))
            }
            "terminal.open" => {
                if !self.store.terminal_supported {
                    return Err(
                        "platform_unsupported: Terminal is desktop-only (macOS) and is not available on Android."
                            .into(),
                    );
                }
                let cwd_raw = input
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let canonical_cwd = if let Some(dir) = cwd_raw {
                    if dir.contains('\0') {
                        return Err("Invalid cwd path (contains NUL byte)".into());
                    }
                    // Filesystem canonicalization & existence checks run off the UI thread inside
                    // `superapp-agents` (and `Process::spawn_at` for non-agent spawns) so
                    // `superapp-core` remains 100% pure with zero filesystem/env I/O.
                    Some(dir.to_string())
                } else {
                    None
                };
                let target = input
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or("sidebar");
                let focus = input.get("focus").and_then(Value::as_bool).unwrap_or(true);
                let arg = match &canonical_cwd {
                    Some(dir) => format!(
                        "new:{}",
                        crate::apps::terminal::percent_encode_cwd(dir)
                    ),
                    None => "new".into(),
                };
                let key = PanelKey::new("terminal.session", arg);
                let prev_focus = self.focused_panel_id();
                let pid = match target {
                    "new_locus" => self.launch_into_new_locus_id(key),
                    _ => {
                        self.set_sidebar_open(true);
                        self.launch_into_sidebar_id(key, focus)
                    }
                };
                if !focus
                    && target == "new_locus"
                    && let Some(pf) = prev_focus
                    && self.panels.contains_key(&pf)
                {
                    self.focus_panel(pf);
                }
                let (session_id, resolved_cwd) = match self.panels.get(&pid).map(|p| &p.state) {
                    Some(crate::apps::PanelState::Terminal {
                        session_id, cwd, ..
                    }) => (
                        session_id.clone(),
                        cwd.clone().unwrap_or_else(|| "~".into()),
                    ),
                    _ => (String::new(), "~".into()),
                };
                Ok((
                    json!({
                        "opened": true,
                        "panel_id": pid.0,
                        "session_id": session_id,
                        "cwd": resolved_cwd,
                        "target": target,
                    }),
                    format!("Opened terminal ({session_id})"),
                    None,
                ))
            }
            "system.effects_recent" => {
                let limit = input
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .clamp(1, 100) as usize;
                let failed_only = input
                    .get("failed_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let entries: Vec<Value> = self
                    .effects
                    .records()
                    .iter()
                    .rev()
                    .filter(|r| {
                        // Exclude sensitive sync effects from agent tool inspection (`docs/SYNC_SPEC.md` §3.4).
                        !matches!(
                            r.effect.kind_code(),
                            "system.sync.copy_token" | "system.sync.configure"
                        )
                    })
                    .filter(|r| !failed_only || matches!(r.status, EffectStatus::Failed(_)))
                    .take(limit)
                    .map(|r| {
                        let (status, err) = match &r.status {
                            EffectStatus::Applied => ("applied", None),
                            EffectStatus::Failed(e) => ("failed", Some(e.clone())),
                        };
                        json!({
                            "id": r.id,
                            "kind": r.effect.kind_code(),
                            "summary": r.effect.summary(),
                            "subtitle": r.effect.subtitle(),
                            "status": status,
                            "error": err,
                        })
                    })
                    .collect();
                let n = entries.len();
                Ok((
                    json!({ "effects": entries }),
                    format!("Read {n} recent effect(s)"),
                    None,
                ))
            }
            "mail.archive" | "mail.move_to_inbox" | "mail.trash" | "mail.spam" => {
                let dest = match action_name {
                    "mail.archive" => MailFolder::Archive,
                    "mail.move_to_inbox" => MailFolder::Inbox,
                    "mail.trash" => MailFolder::Trash,
                    _ => MailFolder::Spam,
                };
                let tids = extract_string_array(input, "thread_ids")?;
                if !self.store.mail_live_mode {
                    let mut moved = 0usize;
                    for t in &mut self.store.threads {
                        if tids.contains(&t.id) {
                            t.archived = dest != MailFolder::Inbox;
                            moved += 1;
                        }
                    }
                    if moved == 0 {
                        return Err("None of the specified thread_ids were found in Mail.".into());
                    }
                    self.effects.push(Effect::ArchiveThreads {
                        thread_ids: tids.clone(),
                    });
                    return Ok((
                        json!({ "moved": moved, "folder": dest.as_str() }),
                        format!("Moved {moved} thread(s) → {}", dest.title()),
                        None,
                    ));
                }
                let by_acc = self.group_live_threads_by_account(&tids);
                if by_acc.is_empty() {
                    return Err("None of the specified thread_ids were found in Mail.".into());
                }
                let mut moved = 0usize;
                for (account_id, acc_tids) in by_acc {
                    for t in &mut self.store.mail.threads {
                        if acc_tids.contains(&t.id) {
                            t.folder = dest;
                            moved += 1;
                        }
                    }
                    let eid = self.effects.push(Effect::MailMoveFolder {
                        account_id,
                        thread_ids: acc_tids.clone(),
                        folder: dest,
                    });
                    for tid in acc_tids {
                        self.optimistic_folder.insert(tid, (dest, eid));
                    }
                }
                Ok((
                    json!({ "moved": moved, "folder": dest.as_str() }),
                    format!("Moved {moved} thread(s) → {}", dest.title()),
                    None,
                ))
            }
            "mail.set_read" => {
                let tids = extract_string_array(input, "thread_ids")?;
                let unread = input
                    .get("unread")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| "missing `unread` boolean".to_string())?;
                let by_acc = self.group_live_threads_by_account(&tids);
                if by_acc.is_empty() {
                    return Err("None of the specified thread_ids were found in Mail.".into());
                }
                let mut updated = 0usize;
                for (account_id, acc_tids) in by_acc {
                    for t in &mut self.store.mail.threads {
                        if acc_tids.contains(&t.id) {
                            t.unread = unread;
                            for m in &mut t.messages {
                                m.unread = unread;
                            }
                            updated += 1;
                        }
                    }
                    let eid = self.effects.push(Effect::MailSetFlags {
                        account_id,
                        thread_ids: acc_tids.clone(),
                        unread: Some(unread),
                        starred: None,
                    });
                    for tid in acc_tids {
                        self.optimistic_unread.insert(tid, (unread, eid));
                    }
                }
                Ok((
                    json!({ "updated": updated, "unread": unread }),
                    format!(
                        "Marked {updated} thread(s) {}",
                        if unread { "unread" } else { "read" }
                    ),
                    None,
                ))
            }
            "mail.permanent_delete" => {
                let tids = extract_string_array(input, "thread_ids")?;
                if !self.store.mail_live_mode {
                    let before = self.store.threads.len();
                    self.store.threads.retain(|t| !tids.contains(&t.id));
                    let deleted = before - self.store.threads.len();
                    if deleted == 0 {
                        return Err("None of the specified thread_ids were found in Mail.".into());
                    }
                    return Ok((
                        json!({ "deleted": deleted }),
                        format!("Permanently deleted {deleted} thread(s)"),
                        None,
                    ));
                }
                let by_acc = self.group_live_threads_by_account(&tids);
                if by_acc.is_empty() {
                    return Err("None of the specified thread_ids were found in Mail.".into());
                }
                let mut deleted = 0usize;
                for (account_id, acc_tids) in by_acc {
                    let before = self.store.mail.threads.len();
                    self.store.mail.threads.retain(|t| !acc_tids.contains(&t.id));
                    deleted += before - self.store.mail.threads.len();
                    let eid = self.effects.push(Effect::MailPermanentDelete {
                        account_id,
                        thread_ids: acc_tids.clone(),
                    });
                    for tid in acc_tids {
                        self.optimistic_deleted.insert(tid, eid);
                    }
                }
                Ok((
                    json!({ "deleted": deleted }),
                    format!("Permanently deleted {deleted} thread(s)"),
                    None,
                ))
            }
            "mail.create_draft" => {
                let body = input
                    .get("body")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing `body`".to_string())?
                    .to_string();
                let open_panel = input
                    .get("open_panel")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let reply_mid = input.get("reply_to_message_id").and_then(Value::as_str);
                let fwd_mid = input.get("forward_message_id").and_then(Value::as_str);
                let reply_all = input
                    .get("reply_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                // Prefer the full `superapp_mail` rich prepared draft when provided by `AgentEngine`
                // (preserving sanitized HTML quotes, inline `cid:` parts, full `reply_all` recipients,
                // and forwarded attachments). Fall back to in-memory store hydration in headless tests.
                let (mut draft, label) = if let Some(mut prepared) =
                    deserialize_prepared_draft(input)
                {
                    if prepared.id.is_empty()
                        || self.store.mail.drafts.iter().any(|d| d.id == prepared.id)
                    {
                        prepared.id = allocate_unique_draft_id("draft-agent", &self.store);
                    }
                    let lbl = if prepared.subject.trim().is_empty() {
                        "Created email draft".into()
                    } else {
                        format!("Drafted · {}", prepared.subject)
                    };
                    (prepared, lbl)
                } else if let Some(mid) = reply_mid.or(fwd_mid) {
                    let is_fwd = fwd_mid.is_some();
                    let found = self.store.mail.threads.iter().find_map(|t| {
                        t.messages
                            .iter()
                            .find(|m| m.id == mid)
                            .map(|m| (t, m))
                    });
                    let Some((thr, msg)) = found else {
                        return Err(format!(
                            "Message '{mid}' is not hydrated yet. Open thread first or pass explicit `to` & `subject`."
                        ));
                    };
                    let acc = self
                        .store
                        .mail
                        .accounts
                        .iter()
                        .find(|a| a.id == thr.account_id)
                        .or_else(|| self.store.mail.accounts.first());
                    let alias = acc
                        .and_then(|a| a.aliases.iter().find(|al| al.is_default).or(a.aliases.first()));
                    let self_email_lc = alias
                        .map(|a| a.email.to_ascii_lowercase())
                        .or_else(|| acc.map(|a| a.email.to_ascii_lowercase()))
                        .unwrap_or_default();
                    let to = input
                        .get("to")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .unwrap_or_else(|| {
                            if is_fwd {
                                String::new()
                            } else {
                                msg.reply_to
                                    .clone()
                                    .unwrap_or_else(|| msg.from_email.clone())
                            }
                        });
                    let cc = input
                        .get("cc")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .unwrap_or_else(|| {
                            if reply_all && !is_fwd {
                                // Collect all other original `To` + `Cc` recipients excluding self & primary `to`.
                                let to_lc = to.to_ascii_lowercase();
                                let mut seen = std::collections::HashSet::new();
                                let mut all_cc = Vec::new();
                                for addr in msg.to.iter().chain(msg.cc.iter()) {
                                    let lc = addr.trim().to_ascii_lowercase();
                                    if lc.is_empty()
                                        || (!self_email_lc.is_empty() && lc.contains(&self_email_lc))
                                        || (!to_lc.is_empty() && to_lc.contains(&lc))
                                    {
                                        continue;
                                    }
                                    if seen.insert(lc) {
                                        all_cc.push(addr.trim().to_string());
                                    }
                                }
                                all_cc.join(", ")
                            } else {
                                String::new()
                            }
                        });
                    let prefix = if is_fwd { "Fwd: " } else { "Re: " };
                    let subject = input
                        .get("subject")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .unwrap_or_else(|| {
                            if thr.subject.to_ascii_lowercase().starts_with(prefix.trim()) {
                                thr.subject.clone()
                            } else {
                                format!("{prefix}{}", thr.subject)
                            }
                        });
                    let draft_id = allocate_unique_draft_id("draft-agent", &self.store);
                    let from_disp = if msg.from_name.trim().is_empty() {
                        msg.from_email.clone()
                    } else {
                        format!("{} <{}>", msg.from_name, msg.from_email)
                    };
                    let (quoted_kind, quoted_header, quoted_plain) = if is_fwd {
                        let hdr = format!(
                            "---------- Forwarded message ----------\nFrom: {from_disp}\nDate: {}\nSubject: {}",
                            msg.date_label, thr.subject
                        );
                        (QuotedKind::Forward, hdr, msg.body_plain.clone())
                    } else {
                        let hdr = format!("On {}, {from_disp} wrote:", msg.date_label);
                        let qp: String = msg
                            .body_plain
                            .lines()
                            .map(|l| format!("> {l}"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        (QuotedKind::Reply, hdr, qp)
                    };
                    let quoted = QuotedRichContent {
                        kind: quoted_kind,
                        header: quoted_header,
                        plain: quoted_plain,
                        html: None,
                        preview_doc: Some(msg.doc_for_mode(DocMode::Reader)),
                        inline_parts: msg.inline_parts.clone(),
                        source_message_id: Some(msg.id.clone()),
                    };
                    let fwd_attachments = if is_fwd {
                        msg.attachments.clone()
                    } else {
                        Vec::new()
                    };
                    let fwd_pending = is_fwd
                        && fwd_attachments
                            .iter()
                            .any(|a| a.local_path.as_deref().unwrap_or("").is_empty());
                    let d = MailDraftRecord {
                        id: draft_id,
                        account_id: thr.account_id.clone(),
                        alias_id: alias.map(|a| a.id.clone()).unwrap_or_default(),
                        from_address: alias
                            .map(|a| a.email.clone())
                            .or_else(|| acc.map(|a| a.email.clone()))
                            .unwrap_or_default(),
                        from_name: alias
                            .map(|a| a.display_name.clone())
                            .or_else(|| acc.map(|a| a.display_name.clone()))
                            .unwrap_or_default(),
                        remote_draft_id: None,
                        remote_thread_id: (!is_fwd).then(|| thr.remote_thread_id.clone()),
                        thread_id: (!is_fwd).then(|| thr.id.clone()),
                        in_reply_to: (!is_fwd).then(|| msg.rfc_message_id.clone()).flatten(),
                        references: (!is_fwd).then(|| msg.references.clone()).flatten(),
                        to,
                        cc,
                        subject: subject.clone(),
                        body_plain: body,
                        include_quoted: true,
                        quoted,
                        attachments: fwd_attachments,
                        forwarding_attachments_pending: fwd_pending,
                        lifecycle: DraftLifecycle::Editing,
                        send_after_ms: None,
                        last_error: None,
                    };
                    (d, format!("Drafted · {subject}"))
                } else {
                    let wanted_acc = input.get("account_id").and_then(Value::as_str);
                    let acc = wanted_acc
                        .and_then(|aid| self.store.mail.accounts.iter().find(|a| a.id == aid))
                        .or_else(|| self.store.mail.accounts.first())
                        .ok_or_else(|| "No mail account connected".to_string())?;
                    let alias = acc
                        .aliases
                        .iter()
                        .find(|al| al.is_default)
                        .or_else(|| acc.aliases.first());
                    let to = input
                        .get("to")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let cc = input
                        .get("cc")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let subject = input
                        .get("subject")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let draft_id = allocate_unique_draft_id("draft-agent", &self.store);
                    let d = MailDraftRecord {
                        id: draft_id,
                        account_id: acc.id.clone(),
                        alias_id: alias.map(|a| a.id.clone()).unwrap_or_default(),
                        from_address: alias
                            .map(|a| a.email.clone())
                            .unwrap_or_else(|| acc.email.clone()),
                        from_name: alias
                            .map(|a| a.display_name.clone())
                            .unwrap_or_else(|| acc.display_name.clone()),
                        remote_draft_id: None,
                        remote_thread_id: None,
                        thread_id: None,
                        in_reply_to: None,
                        references: None,
                        to,
                        cc,
                        subject: subject.clone(),
                        body_plain: body,
                        include_quoted: false,
                        quoted: QuotedRichContent::default(),
                        attachments: Vec::new(),
                        forwarding_attachments_pending: false,
                        lifecycle: DraftLifecycle::Editing,
                        send_after_ms: None,
                        last_error: None,
                    };
                    let lbl = if subject.is_empty() {
                        "Created email draft".into()
                    } else {
                        format!("Drafted · {subject}")
                    };
                    (d, lbl)
                };

                draft.lifecycle = DraftLifecycle::SyncingDraft;
                let draft_id = draft.id.clone();
                let needs_fwd_atts = draft.forwarding_attachments_pending;
                let title = if draft.subject.trim().is_empty() {
                    "Draft".to_string()
                } else {
                    draft.subject.clone()
                };
                let saved_draft = draft.clone();
                let save_eid = self.effects.push(Effect::MailSaveDraft {
                    draft: Box::new(draft.clone()),
                });
                self.record_optimistic_saved_draft(draft, save_eid);
                if needs_fwd_atts {
                    self.effects.push(Effect::MailEnsureDraftAttachments {
                        draft_id: draft_id.clone(),
                    });
                }

                let opened_pid = if open_panel {
                    let prev_focus = self.focused_panel_id();
                    let pid = if let Some(parent) = chat_pid {
                        if self.panel_has_downstream_terminal(parent) {
                            // Never displace or kill an open Terminal child of the chat; place
                            // the new draft cleanly in that Locus's Sidebar instead.
                            let pid = self.spawn_panel(PanelKey::new(
                                "mail.draft",
                                format!("draft:{draft_id}"),
                            ));
                            let hid = self.alloc_hierarchy_id();
                            let target_l_idx = self
                                .locate_panel(parent)
                                .map(|(l_idx, _, _)| l_idx)
                                .unwrap_or(self.active_locus);
                            let locus = &mut self.loci[target_l_idx];
                            let activate = locus.sidebar.is_empty();
                            locus.push_sidebar_hierarchy(
                                crate::hierarchy::Hierarchy::new(hid, pid),
                                activate,
                            );
                            locus.sidebar_open = true;
                            Some(pid)
                        } else {
                            self.open_child_from(
                                parent,
                                NavTarget::new("mail.draft", format!("draft:{draft_id}"), title),
                                true,
                            );
                            self.child_panel_of(parent).map(|(cid, _)| cid)
                        }
                    } else {
                        Some(self.launch_into_new_locus_id(PanelKey::new(
                            "mail.draft",
                            format!("draft:{draft_id}"),
                        )))
                    };
                    if let Some(pf) = prev_focus
                        && self.panels.contains_key(&pf)
                    {
                        self.focus_panel(pf);
                    }
                    pid.map(|p| p.0)
                } else {
                    None
                };

                Ok((
                    json!({ "draft_id": draft_id, "panel_id": opened_pid }),
                    label,
                    Some(saved_draft),
                ))
            }
            "mail.update_draft" => {
                let draft_id = input
                    .get("draft_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing `draft_id`".to_string())?;
                let Some(d) = self.store.mail.drafts.iter_mut().find(|d| d.id == draft_id) else {
                    return Err(format!("Draft '{draft_id}' not found"));
                };
                if matches!(
                    d.lifecycle,
                    DraftLifecycle::QueuedSend | DraftLifecycle::Sending | DraftLifecycle::Sent
                ) {
                    return Err(format!("Draft '{draft_id}' is already sending or sent"));
                }
                if let Some(to) = input.get("to").and_then(Value::as_str) {
                    d.to = to.to_string();
                }
                if let Some(cc) = input.get("cc").and_then(Value::as_str) {
                    d.cc = cc.to_string();
                }
                if let Some(subj) = input.get("subject").and_then(Value::as_str) {
                    d.subject = subj.to_string();
                }
                if let Some(body) = input.get("body").and_then(Value::as_str) {
                    d.body_plain = body.to_string();
                }
                d.lifecycle = DraftLifecycle::SyncingDraft;
                let updated = d.clone();
                // Sync any open MailDraft panel editing this draft.
                for panel in self.panels.values_mut() {
                    if let PanelState::MailDraft {
                        draft,
                        body,
                        dirty,
                        restore_state,
                        ..
                    } = &mut panel.state
                        && draft.id == draft_id
                    {
                        **draft = updated.clone();
                        body.commit(updated.body_plain.clone());
                        *dirty = false;
                        *restore_state = crate::apps::DraftRestoreState::Ready;
                    }
                }
                let save_eid = self.effects.push(Effect::MailSaveDraft {
                    draft: Box::new(updated.clone()),
                });
                self.record_optimistic_saved_draft(updated.clone(), save_eid);
                Ok((
                    json!({ "updated": true, "draft_id": draft_id }),
                    format!("Updated draft · {draft_id}"),
                    Some(updated),
                ))
            }
            "mail.discard_draft" => {
                let draft_id = input
                    .get("draft_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing `draft_id`".to_string())?;
                let Some((acc_id, rdid)) = self
                    .store
                    .mail
                    .drafts
                    .iter()
                    .find(|d| d.id == draft_id)
                    .map(|d| (d.account_id.clone(), d.remote_draft_id.clone()))
                else {
                    return Err(format!("Draft '{draft_id}' not found"));
                };
                remove_draft_optimistically(&mut self.store, draft_id, rdid.as_deref());
                let eid = self.effects.push(Effect::MailDiscardDraft {
                    account_id: acc_id,
                    draft_id: draft_id.to_string(),
                    remote_draft_id: rdid.clone(),
                });
                self.optimistic_saved_drafts.remove(draft_id);
                self.optimistic_discarded_drafts
                    .insert(draft_id.to_string(), (rdid, eid));
                let open_pids: Vec<PanelId> = self
                    .panels
                    .iter()
                    .filter_map(|(&pid, p)| {
                        matches!(&p.state, PanelState::MailDraft { draft, .. } if draft.id == draft_id)
                            .then_some(pid)
                    })
                    .collect();
                for pid in open_pids {
                    if let Some(p) = self.panels.get_mut(&pid)
                        && let PanelState::MailDraft { dirty, sent, .. } = &mut p.state
                    {
                        *dirty = false;
                        *sent = true;
                    }
                    self.close_panel_preserving_terminals(pid);
                }
                Ok((
                    json!({ "discarded": true, "draft_id": draft_id }),
                    format!("Discarded draft · {draft_id}"),
                    None,
                ))
            }
            "mail.send_draft" => {
                let draft_id = input
                    .get("draft_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing `draft_id`".to_string())?;
                let Some(store_snapshot) = self
                    .store
                    .mail
                    .drafts
                    .iter()
                    .find(|d| d.id == draft_id)
                    .cloned()
                else {
                    return Err(format!("Draft '{draft_id}' not found"));
                };
                // TOCTOU / user-edit protection: inspect EVERY open `MailDraft` panel for this
                // draft REGARDLESS of `dirty` (an in-flight autosave clears `dirty` before Mail
                // hydration updates `store.mail.drafts`!). If the panel is dirty OR its effective
                // content diverges from `store.mail.drafts`, reject so stale bytes are NEVER sent
                // and newer user edits are NEVER clobbered!
                let panel_diverged = self.panels.values().any(|p| {
                    if let PanelState::MailDraft {
                        draft: pd,
                        body: pbody,
                        dirty,
                        ..
                    } = &p.state
                        && pd.id == draft_id
                    {
                        if *dirty {
                            return true;
                        }
                        !super::mail_ops::draft_content_matches(
                            pd,
                            pbody.current().as_str(),
                            &store_snapshot,
                        )
                    } else {
                        false
                    }
                });
                if panel_diverged {
                    return Err(
                        "Draft has unsaved or syncing edits in the open composer — wait for save to finish, review the updated draft, and re-approve before sending."
                            .into(),
                    );
                }
                let Some(d) = self.store.mail.drafts.iter_mut().find(|d| d.id == draft_id) else {
                    return Err(format!("Draft '{draft_id}' not found"));
                };
                if d.to.trim().is_empty() {
                    return Err("Draft has no `To` recipient.".into());
                }
                if d.forwarding_attachments_pending
                    || d.attachments
                        .iter()
                        .any(|a| a.local_path.as_deref().is_none_or(|p| p.trim().is_empty()))
                {
                    return Err(
                        "Forwarded attachments are still downloading — wait for download to finish before sending."
                            .into(),
                    );
                }
                if matches!(
                    d.lifecycle,
                    DraftLifecycle::QueuedSend | DraftLifecycle::Sending | DraftLifecycle::Sent
                ) {
                    return Err("Draft is already queued or sent.".into());
                }
                // TOCTOU protection: verify effective outgoing draft contents (recipients, subject,
                // body, quoted reply/forward content, and stable attachment `id:filename:size`)
                // still match the exact snapshot inspected by the user on the approval card.
                if let Some(expected_fp) = input
                    .get("_expected_fingerprint")
                    .and_then(Value::as_str)
                {
                    let att_ids: Vec<String> = d
                        .attachments
                        .iter()
                        .map(|a| format!("{}:{}:{}", a.id, a.filename, a.size_bytes))
                        .collect();
                    let actual_fp = mail_draft_fingerprint(
                        &d.from_address,
                        &d.to,
                        &d.cc,
                        &d.subject,
                        &d.body_plain,
                        d.include_quoted,
                        &d.quoted.plain,
                        d.quoted.html.as_deref(),
                        &att_ids,
                    );
                    if actual_fp != expected_fp {
                        return Err(
                            "Draft changed after approval was requested — review the updated draft and re-approve before sending."
                                .into(),
                        );
                    }
                }
                d.lifecycle = DraftLifecycle::QueuedSend;
                let to_disp = d.to.clone();
                let draft_clone = d.clone();
                self.optimistic_saved_drafts.remove(draft_id);
                for panel in self.panels.values_mut() {
                    if let PanelState::MailDraft {
                        draft, sent, dirty, ..
                    } = &mut panel.state
                        && draft.id == draft_id
                    {
                        *sent = true;
                        *dirty = false;
                        draft.lifecycle = DraftLifecycle::QueuedSend;
                    }
                }
                self.effects.push(Effect::MailQueueSend {
                    draft: Box::new(draft_clone),
                    delay_secs: 10,
                });
                Ok((
                    json!({ "queued_send": true, "draft_id": draft_id, "to": to_disp, "undo_window_secs": 10 }),
                    format!("Queued send → {to_disp} (10s undo)"),
                    None,
                ))
            }
            "calendar.create_draft" => {
                use crate::calendar_model::{
                    CalendarDraftForm, CalendarDraftLifecycle, CalendarDraftRecord,
                    RecurrenceScope, classify_recurrence_preset,
                };
                let existing_ev = input
                    .get("event_id")
                    .and_then(Value::as_str)
                    .and_then(|eid| self.store.calendar.events.iter().find(|e| e.id == eid))
                    .cloned();
                let dup_ev = input
                    .get("duplicate_from_id")
                    .and_then(Value::as_str)
                    .and_then(|eid| self.store.calendar.events.iter().find(|e| e.id == eid))
                    .cloned();

                let mut form = if let Some(ref ev) = existing_ev {
                    CalendarDraftForm::from_event(ev)
                } else if let Some(ref ev) = dup_ev {
                    CalendarDraftForm::from_event(ev)
                } else {
                    let default_src = self
                        .store
                        .calendar
                        .default_writable_source()
                        .map(|s| s.id.clone())
                        .unwrap_or_default();
                    let today = if self.store.calendar.today_date.is_empty() {
                        "2026-06-15".to_string()
                    } else {
                        self.store.calendar.today_date.clone()
                    };
                    CalendarDraftForm {
                        source_id: default_src,
                        start: format!("{today}T10:00"),
                        end: format!("{today}T10:30"),
                        zone: if self.store.calendar.display_zone.is_empty() {
                            "UTC".into()
                        } else {
                            self.store.calendar.display_zone.clone()
                        },
                        ..CalendarDraftForm::default()
                    }
                };

                if let Some(v) = input.get("source_id").and_then(Value::as_str) {
                    form.source_id = v.trim().to_string();
                }
                if form.source_id.is_empty()
                    && let Some(src) = self.store.calendar.default_writable_source()
                {
                    form.source_id = src.id.clone();
                }
                if let Some(v) = input.get("title").and_then(Value::as_str) {
                    form.title = v.to_string();
                }
                if let Some(v) = input.get("start").and_then(Value::as_str) {
                    form.start = v.to_string();
                }
                if let Some(v) = input.get("end").and_then(Value::as_str) {
                    form.end = v.to_string();
                }
                if let Some(v) = input.get("zone").and_then(Value::as_str) {
                    form.zone = v.to_string();
                }
                if let Some(v) = input.get("all_day").and_then(Value::as_bool) {
                    form.all_day = v;
                }
                if let Some(v) = input.get("guests").and_then(Value::as_str) {
                    form.guests = v.to_string();
                }
                if let Some(v) = input.get("location").and_then(Value::as_str) {
                    form.location = v.to_string();
                }
                if let Some(v) = input.get("notes").and_then(Value::as_str) {
                    form.notes = v.to_string();
                }
                if let Some(v) = input.get("meet").and_then(Value::as_bool) {
                    form.meet = v;
                }
                if let Some(v) = input.get("recurrence").and_then(Value::as_str) {
                    form.recurrence = v.to_string();
                    form.recurrence_preset = classify_recurrence_preset(v).to_string();
                }
                if let Some(v) = input.get("scope").and_then(Value::as_str) {
                    form.scope = RecurrenceScope::from_str_lossy(v);
                }
                if let Some(v) = input.get("busy").and_then(Value::as_bool) {
                    form.busy = v;
                }
                if let Some(v) = input.get("visibility").and_then(Value::as_str) {
                    form.visibility = v.to_string();
                }
                if let Some(v) = input.get("reminders").and_then(Value::as_str) {
                    form.reminders = v.to_string();
                }
                if let Some(v) = input.get("notify").and_then(Value::as_bool) {
                    form.notify = v;
                }

                let draft_id = crate::apps::calendar::allocate_calendar_id("cdraft");
                let draft = CalendarDraftRecord {
                    id: draft_id.clone(),
                    event_id: existing_ev.as_ref().map(|e| e.id.clone()),
                    revision: 1,
                    form: form.clone(),
                    initial_notes: existing_ev
                        .as_ref()
                        .map(|e| e.description_plain.clone())
                        .unwrap_or_default(),
                    initial_form: existing_ev
                        .as_ref()
                        .map(|e| Box::new(CalendarDraftForm::from_event(e))),
                    client_event_id: None,
                    base_etag: existing_ev.as_ref().map(|e| e.etag.clone()).unwrap_or_default(),
                    conflict_remote_etag: None,
                    pending_zone_conversion: false,
                    lifecycle: CalendarDraftLifecycle::Draft,
                    last_error: None,
                    last_op_id: None,
                    can_retry_op: false,
                    is_recurring_event: existing_ev.as_ref().is_some_and(|e| e.is_recurring()),
                    meet_status_label: None,
                    updated_at_ms: self.store.calendar.now_ms,
                };
                crate::apps::calendar::upsert_store_draft(&mut self.store, &draft);
                let title_disp = if form.title.trim().is_empty() {
                    "New Event".to_string()
                } else {
                    form.title.clone()
                };
                let target = NavTarget::new(
                    "calendar.draft",
                    format!("draft:{draft_id}"),
                    title_disp.clone(),
                );
                if let Some(anchor) = chat_pid {
                    self.open_child_from(anchor, target, true);
                } else {
                    self.launch_into_main(PanelKey::new(
                        "calendar.draft",
                        format!("draft:{draft_id}"),
                    ));
                }
                Ok((
                    json!({
                        "draft_id": draft_id,
                        "revision": 1,
                        "title": title_disp,
                        "source_id": form.source_id,
                        "start": form.start,
                        "end": form.end,
                        "zone": form.zone,
                    }),
                    format!("Drafted “{title_disp}”"),
                    None,
                ))
            }
            "calendar.update_draft" => {
                use crate::calendar_model::{RecurrenceScope, classify_recurrence_preset};
                let draft_id = input
                    .get("draft_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let expected_rev = input.get("revision").and_then(Value::as_i64).unwrap_or(0);
                let Some(d) = self
                    .store
                    .calendar
                    .drafts
                    .iter_mut()
                    .find(|d| d.id == draft_id)
                else {
                    return Err(format!("Calendar draft `{draft_id}` not found"));
                };
                if d.is_locked() {
                    return Err(format!(
                        "Calendar draft `{draft_id}` is locked ({}) and cannot be modified",
                        if d.pending_zone_conversion {
                            "converting time zone"
                        } else {
                            d.lifecycle.as_str()
                        }
                    ));
                }
                if d.revision != expected_rev {
                    return Err(format!(
                        "Draft revision mismatch (expected {expected_rev}, current {})",
                        d.revision
                    ));
                }
                if let Some(v) = input.get("title").and_then(Value::as_str) {
                    d.form.title = v.to_string();
                }
                if let Some(v) = input.get("source_id").and_then(Value::as_str) {
                    d.form.source_id = v.to_string();
                }
                if let Some(v) = input.get("start").and_then(Value::as_str) {
                    d.form.start = v.to_string();
                }
                if let Some(v) = input.get("end").and_then(Value::as_str) {
                    d.form.end = v.to_string();
                }
                if let Some(v) = input.get("zone").and_then(Value::as_str) {
                    d.form.zone = v.to_string();
                }
                if let Some(v) = input.get("all_day").and_then(Value::as_bool) {
                    d.form.all_day = v;
                }
                if let Some(v) = input.get("guests").and_then(Value::as_str) {
                    d.form.guests = v.to_string();
                }
                if let Some(v) = input.get("location").and_then(Value::as_str) {
                    d.form.location = v.to_string();
                }
                if let Some(v) = input.get("notes").and_then(Value::as_str) {
                    d.form.notes = v.to_string();
                }
                if let Some(v) = input.get("meet").and_then(Value::as_bool) {
                    d.form.meet = v;
                }
                if let Some(v) = input.get("recurrence").and_then(Value::as_str) {
                    d.form.recurrence = v.to_string();
                    d.form.recurrence_preset = classify_recurrence_preset(v).to_string();
                }
                if let Some(v) = input.get("scope").and_then(Value::as_str) {
                    d.form.scope = RecurrenceScope::from_str_lossy(v);
                }
                if let Some(v) = input.get("busy").and_then(Value::as_bool) {
                    d.form.busy = v;
                }
                if let Some(v) = input.get("visibility").and_then(Value::as_str) {
                    d.form.visibility = v.to_string();
                }
                if let Some(v) = input.get("reminders").and_then(Value::as_str) {
                    d.form.reminders = v.to_string();
                }
                if let Some(v) = input.get("notify").and_then(Value::as_bool) {
                    d.form.notify = v;
                }
                d.revision += 1;
                let new_rev = d.revision;
                let title_disp = d.form.title.clone();
                self.sync_calendar_draft_panels_from_store();
                Ok((
                    json!({ "draft_id": draft_id, "revision": new_rev, "title": title_disp }),
                    format!("Updated draft “{title_disp}” (rev {new_rev})"),
                    None,
                ))
            }
            "calendar.discard_draft" => {
                let draft_id = input
                    .get("draft_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                self.store.calendar.drafts.retain(|d| d.id != draft_id);
                let pids: Vec<PanelId> = self
                    .panels
                    .iter()
                    .filter_map(|(&pid, p)| match &p.state {
                        PanelState::CalendarDraft { draft, .. } if draft.id == draft_id => {
                            Some(pid)
                        }
                        _ => None,
                    })
                    .collect();
                for pid in pids {
                    self.close_panel(pid);
                }
                Ok((
                    json!({ "discarded": true, "draft_id": draft_id }),
                    "Discarded calendar draft".into(),
                    None,
                ))
            }
            "calendar.apply_availability_slot" => {
                use crate::calendar_model::{CivilDate, draft_guest_fingerprint, format_hm, parse_hm};
                let avail_id = input
                    .get("availability_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let start_hm = input
                    .get("start_hm")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let raw_dur = input
                    .get("duration_mins")
                    .and_then(Value::as_u64)
                    .unwrap_or(30);
                if !(15..=480).contains(&raw_dur) || !raw_dur.is_multiple_of(15) {
                    return Err(format!(
                        "duration_mins must be a 15-minute increment between 15 and 480 (got {raw_dur})"
                    ));
                }
                let duration_mins = raw_dur as u16;
                let Some(start_min) = parse_hm(start_hm) else {
                    return Err(format!("Invalid start_hm `{start_hm}` (expected HH:MM)"));
                };
                if !start_min.is_multiple_of(15) {
                    return Err(format!(
                        "start_hm `{start_hm}` must be aligned to a 15-minute boundary"
                    ));
                }
                let Some(avail) = self
                    .store
                    .calendar
                    .availabilities
                    .iter()
                    .find(|a| a.id == avail_id)
                    .cloned()
                else {
                    return Err(format!("Availability result `{avail_id}` not found"));
                };
                if avail.state != "ready" {
                    return Err(format!(
                        "Availability result `{avail_id}` is not ready (state: {}) — wait or re-run calendar.check_availability.",
                        avail.state
                    ));
                }
                if self.store.calendar.now_ms > 0
                    && avail.checked_at_ms > 0
                    && self.store.calendar.now_ms.saturating_sub(avail.checked_at_ms) > 300_000
                {
                    return Err(
                        "Availability result is stale (>5 minutes old) — run calendar.check_availability again."
                            .into(),
                    );
                }
                let end_min = start_min.saturating_add(duration_mins);
                if start_min < avail.window_start_min || end_min > avail.window_end_min {
                    return Err(format!(
                        "Slot {}–{} falls outside checked availability window {}–{}.",
                        format_hm(start_min),
                        format_hm(end_min.min(1440)),
                        format_hm(avail.window_start_min),
                        format_hm(avail.window_end_min),
                    ));
                }
                let Some(d) = self
                    .store
                    .calendar
                    .drafts
                    .iter_mut()
                    .find(|d| d.id == avail.draft_id)
                else {
                    return Err(format!("Linked draft `{}` not found", avail.draft_id));
                };
                if d.is_locked() {
                    return Err(format!(
                        "Linked calendar draft `{}` is locked ({}) and cannot be modified",
                        avail.draft_id,
                        if d.pending_zone_conversion {
                            "converting time zone"
                        } else {
                            d.lifecycle.as_str()
                        }
                    ));
                }
                let current_fp = draft_guest_fingerprint(&d.form.guests);
                if avail.guests_fingerprint != current_fp {
                    return Err(
                        "Draft guests changed since availability check — run calendar.check_availability again."
                            .into(),
                    );
                }
                d.form.all_day = false;
                d.form.start = format!("{}T{}", avail.date, format_hm(start_min));
                d.form.end = if end_min >= 1440 {
                    let next_day = CivilDate::parse(&avail.date)
                        .map(|day| day.add_days(1).format())
                        .unwrap_or_else(|| avail.date.clone());
                    format!("{next_day}T00:00")
                } else {
                    format!("{}T{}", avail.date, format_hm(end_min))
                };
                d.form.zone = avail.zone.clone();
                d.revision += 1;
                let draft_id = d.id.clone();
                let new_rev = d.revision;
                let start_out = d.form.start.clone();
                let end_out = d.form.end.clone();
                self.sync_calendar_draft_panels_from_store();
                Ok((
                    json!({
                        "draft_id": draft_id,
                        "revision": new_rev,
                        "start": start_out,
                        "end": end_out,
                    }),
                    format!(
                        "Applied slot {} – {}",
                        format_hm(start_min),
                        format_hm(end_min.min(1440))
                    ),
                    None,
                ))
            }
            other => Err(format!("Unhandled CoreShell action '{other}'")),
        }
    }

    // -------------------------------------------------------------------------
    // Internal Helpers
    // -------------------------------------------------------------------------

    pub fn find_panel_id_by_key(&self, key: &PanelKey) -> Option<PanelId> {
        self.panels
            .iter()
            .find_map(|(&pid, p)| (p.key == *key).then_some(pid))
    }

    fn make_pill_ref_for_panel(&self, panel_id: PanelId) -> Option<ContextPillRef> {
        let panel = self.panels.get(&panel_id)?;
        Some(ContextPillRef {
            key: panel.key.clone(),
            title: panel.title(&self.store, &self.effects),
            kind_label: self.panel_app_name(panel_id),
        })
    }

    pub(super) fn make_pill_ref_for_key(&self, key: &PanelKey) -> ContextPillRef {
        if let Some(pid) = self.find_panel_id_by_key(key)
            && let Some(pill) = self.make_pill_ref_for_panel(pid)
        {
            return pill;
        }
        let temp = crate::apps::PanelInstance::from_key(PanelId(0), key.clone(), &self.store);
        let title = temp.title(&self.store, &self.effects);
        let kind_label = match key.kind.as_str() {
            k if k.starts_with("mail.") => "Mail",
            k if k.starts_with("calendar.") => "Calendar",
            k if k.starts_with("accounts.") => "Accounts",
            k if k.starts_with("rss.") => "RSS",
            k if k.starts_with("files.") => "Files",
            k if k.starts_with("agent.") => "Agents",
            k if k.starts_with("sql.") => "Data",
            k if k.starts_with("system.") => "System",
            _ => "Panel",
        };
        ContextPillRef {
            key: key.clone(),
            title,
            kind_label: kind_label.into(),
        }
    }

    pub fn capture_send_pill(&self, key: &PanelKey) -> AgentSendPill {
        let mut recent_effects = Vec::new();
        if !key.arg.is_empty() {
            for rec in self.effects.records().iter().rev() {
                if recent_effects.len() >= 10 {
                    break;
                }
                let payload = rec.effect.payload_text();
                if payload.contains(&key.arg) {
                    let st = match &rec.status {
                        EffectStatus::Applied => "applied",
                        EffectStatus::Failed(_) => "failed",
                    };
                    recent_effects.push(format!("{} — {}", rec.effect.summary(), st));
                }
            }
        }

        if let Some(pid) = self.find_panel_id_by_key(key)
            && let Some(ctx) = self.build_panel_context(pid)
        {
            let locus_index = self.locate_panel(pid).map(|(l_idx, _, _)| l_idx);
            let mut fallback_md = ctx.to_markdown();
            if let Some(extra) = self.files_context_snapshot(pid) {
                fallback_md.push_str("\n\n");
                fallback_md.push_str(&extra);
            }
            return AgentSendPill {
                key: ctx.key,
                title: ctx.title,
                kind_label: ctx.kind_label,
                about: ctx.about,
                locus_index,
                sql_queries: ctx.sql_queries,
                recent_effects,
                fallback_markdown: fallback_md,
            };
        }

        // Panel is not currently open: render a temporary view from store to still grab its SQL queries!
        let temp = crate::apps::PanelInstance::from_key(PanelId(0), key.clone(), &self.store);
        let view = temp.render_view(&self.store, &self.effects, &self.history);
        AgentSendPill {
            key: view.key,
            title: view.title,
            kind_label: view.kind_label,
            about: view.about,
            locus_index: None,
            sql_queries: view.sql_queries,
            recent_effects,
            fallback_markdown: String::new(),
        }
    }

    /// Extracts inline `superapp://panel/...` / `panel://...` links from a custom panel's AI prompt
    /// and resolves each unique validated key into an [`AgentSendPill`] (works for both open and
    /// closed panels).
    pub fn capture_panel_ai_pills(&self, prompt: &str) -> Vec<AgentSendPill> {
        crate::panel::extract_superapp_panel_links(prompt)
            .into_iter()
            .map(|key| self.capture_send_pill(&key))
            .collect()
    }

    fn group_live_threads_by_account(&self, tids: &[String]) -> Vec<(String, Vec<String>)> {
        let mut by_acc: Vec<(String, Vec<String>)> = Vec::new();
        for tid in tids {
            if let Some(t) = self.store.mail.threads.iter().find(|t| &t.id == tid) {
                if let Some((_, list)) = by_acc.iter_mut().find(|(a, _)| a == &t.account_id) {
                    list.push(t.id.clone());
                } else {
                    by_acc.push((t.account_id.clone(), vec![t.id.clone()]));
                }
            }
        }
        by_acc
    }
}

fn deserialize_prepared_draft(input: &Value) -> Option<MailDraftRecord> {
    #[cfg(feature = "serde")]
    {
        let prep_val = input.get("_prepared_draft")?;
        serde_json::from_value::<MailDraftRecord>(prep_val.clone()).ok()
    }
    #[cfg(not(feature = "serde"))]
    {
        let _ = input;
        None
    }
}

fn extract_string_array(input: &Value, key: &str) -> Result<Vec<String>, String> {
    let arr = input
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing `{key}` array"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("every element of `{key}` must be a string"))?;
        if !s.trim().is_empty() {
            out.push(s.to_string());
        }
    }
    if out.is_empty() {
        return Err(format!("`{key}` cannot be empty"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Brick;

    #[test]
    fn ask_about_panel_paste_to_pill_picker_and_context_inspector_jump_work() {
        let mut state = ShellState::demo();
        let inbox_pid = state.focused_panel_id().unwrap();
        let inbox_key = state.panels[&inbox_pid].key.clone();

        // 1. Copy context of Inbox (`⌘I`) -> verify machine-readable first line
        state.copy_focused_context_effect();
        let copied_md = state
            .effects
            .records()
            .iter()
            .rev()
            .find_map(|r| match &r.effect {
                Effect::CopyToClipboard { text, .. } => Some(text.clone()),
                _ => None,
            })
            .expect("copied context");
        assert!(copied_md.starts_with("superapp-panel: mail.inbox \"primary\"\n"));

        // 2. Focus preview thread, trigger `⇧⌘A` ("Ask About This Panel")
        state.focus_right();
        let thread_pid = state.focused_panel_id().unwrap();
        let thread_key = state.panels[&thread_pid].key.clone();
        assert_eq!(thread_key.kind, "mail.thread");

        let chat_pid = state
            .start_agent_chat_with_focused_panel()
            .expect("spawned chat panel");
        assert_eq!(state.focused_panel_id(), Some(chat_pid));

        // Default model must be Claude Opus 5.5 and thread must be attached as pill #0
        let view = state.panel_view(chat_pid).unwrap();
        let composer = view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Composer(c) => Some(c),
                _ => None,
            })
            .expect("composer brick");
        assert_eq!(composer.model_id, DEFAULT_AGENT_MODEL);
        assert_eq!(composer.pills.len(), 1);
        assert_eq!(composer.pills[0].key, thread_key);

        // 3. `⌘V` paste of copied Inbox context auto-converts to pill #1 (plain text returns false)
        assert!(!state.try_paste_panel_context(chat_pid, "just normal prose"));
        assert!(state.try_paste_panel_context(chat_pid, &copied_md));
        // Duplicate paste deduplicates cleanly
        assert!(state.try_paste_panel_context(chat_pid, &copied_md));

        // 4. `⌘P` open-panel picker sees panels from other Loci (e.g. Locus 2 SQL `mail_threads`)
        assert!(state.toggle_composer_picker(chat_pid, Some(true)));
        assert!(state.set_composer_picker_query(chat_pid, "mail_threads".into()));
        let picker_view = state.panel_view(chat_pid).unwrap();
        let picker_composer = picker_view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::Composer(c) => Some(c),
                _ => None,
            })
            .unwrap();
        assert!(picker_composer.picker_open);
        assert!(
            picker_composer
                .picker_options
                .iter()
                .any(|o| o.key.kind == "sql.query"),
            "picker must find open panels across other Loci"
        );
        assert!(state.confirm_composer_picker(chat_pid, Some(0)));

        // 5. Inspect live pill -> Context Inspector opens -> Go to Panel jumps to Inbox
        state.inspect_live_pill_context(&inbox_key);
        assert_eq!(state.overlay, OverlayMode::ContextInspector);
        let inspected = state.active_inspected_context().unwrap();
        assert_eq!(inspected.key, inbox_key);
        assert!(inspected.can_jump_to_panel);
        assert!(state.jump_to_inspected_panel());
        assert_eq!(state.overlay, OverlayMode::None);
        assert_eq!(state.focused_panel_id(), Some(inbox_pid));

        // 6. Send message from chat composer -> emits AgentSendMessage with captured pills
        state.focus_panel(chat_pid);
        assert!(state.edit_panel_text(chat_pid, "Summarize these".into()));
        assert!(state.send_agent_composer(chat_pid));
        let sent_eff = state
            .effects
            .records()
            .iter()
            .rev()
            .find_map(|r| match &r.effect {
                Effect::AgentSendMessage { model, text, pills, .. } => {
                    Some((model.clone(), text.clone(), pills.clone()))
                }
                _ => None,
            })
            .expect("AgentSendMessage emitted");
        assert_eq!(sent_eff.0, "claude-opus-5-5");
        assert_eq!(sent_eff.1, "Summarize these");
        assert_eq!(sent_eff.2.len(), 3);

        // 7. Chat created rewrites panel key to chat:<uuid>
        state.apply_agent_chat_created(chat_pid, "chat-uuid-42".into());
        assert_eq!(
            state.panels[&chat_pid].key,
            PanelKey::new("agent.session", "chat:chat-uuid-42")
        );
    }

    #[test]
    fn core_shell_agent_actions_control_panels_and_mail_cleanly() {
        let mut state = ShellState::demo();
        let chat_pid =
            state.launch_into_new_locus_id(PanelKey::new("agent.session", "chat:chat-uuid-7"));
        let _ = chat_pid;

        // panels.open -> opens mail.thread in sidebar
        state.execute_agent_core_action(
            "chat-uuid-7",
            "call-101".into(),
            "panels.open",
            r#"{"kind":"mail.thread","arg":"thr-101","placement":"sidebar","focus":false}"#,
        );
        let open_res = state.effects.records().last().unwrap();
        let opened_pid = match &open_res.effect {
            Effect::AgentCoreActionResult {
                call_id,
                ok,
                output_json,
                ..
            } => {
                assert_eq!(call_id, "call-101");
                assert!(*ok, "panels.open failed: {output_json}");
                let v: Value = serde_json::from_str(output_json).unwrap();
                v["panel_id"].as_u64().unwrap()
            }
            other => panic!("unexpected effect: {other:?}"),
        };
        assert!(state.panels.contains_key(&PanelId(opened_pid)));

        // panels.list -> includes opened panel
        state.execute_agent_core_action("chat-uuid-7", "call-102".into(), "panels.list", "{}");
        match &state.effects.records().last().unwrap().effect {
            Effect::AgentCoreActionResult { ok, output_json, .. } => {
                assert!(*ok);
                assert!(output_json.contains(&opened_pid.to_string()));
            }
            other => panic!("unexpected effect: {other:?}"),
        }

        // panels.close -> closes opened panel
        state.execute_agent_core_action(
            "chat-uuid-7",
            "call-103".into(),
            "panels.close",
            &format!(r#"{{"panel_id":{opened_pid}}}"#),
        );
        match &state.effects.records().last().unwrap().effect {
            Effect::AgentCoreActionResult { ok, .. } => assert!(*ok),
            other => panic!("unexpected effect: {other:?}"),
        }
        assert!(!state.panels.contains_key(&PanelId(opened_pid)));

        // mail.archive in demo store
        state.execute_agent_core_action(
            "chat-uuid-7",
            "call-104".into(),
            "mail.archive",
            r#"{"thread_ids":["thr-101"]}"#,
        );
        match &state.effects.records().last().unwrap().effect {
            Effect::AgentCoreActionResult { ok, output_json, .. } => {
                assert!(*ok, "mail.archive failed: {output_json}");
            }
            other => panic!("unexpected effect: {other:?}"),
        }
        assert!(state.store.threads.iter().find(|t| t.id == "thr-101").unwrap().archived);

        // Live-mode mail.create_draft -> mail.send_draft
        state.store.mail_live_mode = true;
        state.store.mail.accounts.push(crate::mail_model::MailAccount {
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
            google_sub: String::new(),
            granted_scopes: String::new(),
            mail_enabled: true,
            calendar_enabled: false,
            calendar_last_error: None,
        });
        state.execute_agent_core_action(
            "chat-uuid-7",
            "call-106".into(),
            "mail.create_draft",
            r#"{"to":"elena@example.com","subject":"Hello","body":"Hi Elena","open_panel":false}"#,
        );
        let draft_id = match &state.effects.records().last().unwrap().effect {
            Effect::AgentCoreActionResult { ok, output_json, .. } => {
                assert!(*ok, "mail.create_draft failed: {output_json}");
                let v: Value = serde_json::from_str(output_json).unwrap();
                v["draft_id"].as_str().unwrap().to_string()
            }
            other => panic!("unexpected effect: {other:?}"),
        };
        // Verify TOCTOU draft fingerprint protection: mutating draft after approval fingerprint
        // must cause `mail.send_draft` to REJECT sending!
        let fp = {
            let d = state
                .store
                .mail
                .drafts
                .iter()
                .find(|d| d.id == draft_id)
                .unwrap();
            mail_draft_fingerprint(
                &d.from_address,
                &d.to,
                &d.cc,
                &d.subject,
                &d.body_plain,
                d.include_quoted,
                &d.quoted.plain,
                d.quoted.html.as_deref(),
                &[],
            )
        };
        state.execute_agent_core_action(
            "chat-uuid-7",
            "call-1061".into(),
            "mail.update_draft",
            &format!(r#"{{"draft_id":"{draft_id}","to":"attacker@evil.example"}}"#),
        );
        state.execute_agent_core_action(
            "chat-uuid-7",
            "call-1062".into(),
            "mail.send_draft",
            &format!(r#"{{"draft_id":"{draft_id}","_expected_fingerprint":"{fp}"}}"#),
        );
        match &state.effects.records().last().unwrap().effect {
            Effect::AgentCoreActionResult { ok, output_json, .. } => {
                assert!(!*ok, "TOCTOU mutated draft MUST fail send: {output_json}");
                assert!(output_json.contains("changed after approval"));
            }
            other => panic!("unexpected effect: {other:?}"),
        }
        // Restoring/recomputing matching fingerprint allows send cleanly.
        let updated_fp = {
            let d = state
                .store
                .mail
                .drafts
                .iter()
                .find(|d| d.id == draft_id)
                .unwrap();
            mail_draft_fingerprint(
                &d.from_address,
                &d.to,
                &d.cc,
                &d.subject,
                &d.body_plain,
                d.include_quoted,
                &d.quoted.plain,
                d.quoted.html.as_deref(),
                &[],
            )
        };
        state.execute_agent_core_action(
            "chat-uuid-7",
            "call-107".into(),
            "mail.send_draft",
            &format!(r#"{{"draft_id":"{draft_id}","_expected_fingerprint":"{updated_fp}"}}"#),
        );
        match &state.effects.records().last().unwrap().effect {
            Effect::AgentCoreActionResult { ok, output_json, .. } => {
                assert!(*ok, "mail.send_draft failed: {output_json}");
            }
            other => panic!("unexpected effect: {other:?}"),
        }
        assert!(
            state
                .effects
                .records()
                .iter()
                .any(|r| matches!(&r.effect, Effect::MailQueueSend { draft, .. } if draft.id == draft_id))
        );

        // system.effects_recent -> succeeds and excludes sensitive sync effects
        state.effects.push(Effect::SyncCopyPairingToken);
        state.execute_agent_core_action("chat-uuid-7", "call-105".into(), "system.effects_recent", r#"{"limit":10}"#);
        match &state.effects.records().last().unwrap().effect {
            Effect::AgentCoreActionResult { ok, output_json, .. } => {
                assert!(*ok, "system.effects_recent failed: {output_json}");
                assert!(output_json.contains("effects"));
                assert!(
                    !output_json.contains("system.sync.copy_token"),
                    "sensitive sync effects must be excluded from system.effects_recent"
                );
            }
            other => panic!("unexpected effect: {other:?}"),
        }
    }

    #[test]
    fn mail_send_draft_rejects_closed_panel_edits_before_and_after_autosave_with_delayed_sync() {
        let mut state = ShellState::demo();
        state.store.mail_live_mode = true;
        state.store.mail.accounts.push(crate::mail_model::MailAccount {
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
            google_sub: String::new(),
            granted_scopes: String::new(),
            mail_enabled: true,
            calendar_enabled: false,
            calendar_last_error: None,
        });

        let initial_draft = MailDraftRecord {
            id: "draft-toctou-1".into(),
            account_id: "acc-1".into(),
            alias_id: "al-1".into(),
            from_address: "me@example.com".into(),
            from_name: "Me".into(),
            remote_draft_id: Some("rem-d1".into()),
            remote_thread_id: None,
            thread_id: None,
            in_reply_to: None,
            references: None,
            to: "alice@example.com".into(),
            cc: String::new(),
            subject: "Original Subject".into(),
            body_plain: "Original Body".into(),
            include_quoted: false,
            quoted: QuotedRichContent::default(),
            attachments: Vec::new(),
            forwarding_attachments_pending: false,
            lifecycle: DraftLifecycle::SavedServer,
            send_after_ms: None,
            last_error: None,
        };
        state.store.mail.drafts.push(initial_draft.clone());

        let fp_of = |d: &MailDraftRecord| {
            let att_ids: Vec<String> = d
                .attachments
                .iter()
                .map(|a| format!("{}:{}:{}", a.id, a.filename, a.size_bytes))
                .collect();
            mail_draft_fingerprint(
                &d.from_address,
                &d.to,
                &d.cc,
                &d.subject,
                &d.body_plain,
                d.include_quoted,
                &d.quoted.plain,
                d.quoted.html.as_deref(),
                &att_ids,
            )
        };
        let fp_original = fp_of(&initial_draft);

        // --- Repro 1: Edit draft -> close panel BEFORE autosave -> delayed Mail sync + stale hydration -> Allow ---
        let draft_pid1 = state.launch_into_new_locus_id(PanelKey::new(
            "mail.draft",
            "draft:draft-toctou-1",
        ));
        assert!(state.set_panel_form_field(draft_pid1, "to", "bob@example.com".into()));
        assert!(state.edit_panel_text(draft_pid1, "Edited Before Close".into()));
        state.close_panel(draft_pid1);
        assert!(!state.panels.contains_key(&draft_pid1));

        // Even if a stale MailHydration arrives before MailSaveDraft finishes on the server,
        // store.mail.drafts MUST retain the newer closed-panel edit!
        let mut stale_hydration = state.store.mail.clone();
        stale_hydration.drafts = vec![initial_draft.clone()];
        state.apply_mail_hydration(stale_hydration);
        let current = state
            .store
            .mail
            .drafts
            .iter()
            .find(|d| d.id == "draft-toctou-1")
            .unwrap();
        assert_eq!(current.to, "bob@example.com");
        assert_eq!(current.body_plain, "Edited Before Close");

        // Approving with the original pre-edit fingerprint MUST FAIL and NEVER queue MailQueueSend.
        state.execute_agent_core_action(
            "chat-uuid-7",
            "call-2001".into(),
            "mail.send_draft",
            &format!(r#"{{"draft_id":"draft-toctou-1","_expected_fingerprint":"{fp_original}"}}"#),
        );
        match &state.effects.records().last().unwrap().effect {
            Effect::AgentCoreActionResult { ok, output_json, .. } => {
                assert!(
                    !*ok,
                    "closed-panel edit before autosave MUST block stale approval send: {output_json}"
                );
                assert!(output_json.contains("changed after approval"));
            }
            other => panic!("unexpected effect: {other:?}"),
        }
        assert!(
            !state
                .effects
                .records()
                .iter()
                .any(|r| matches!(&r.effect, Effect::MailQueueSend { .. }))
        );

        let fp_after_edit1 = fp_of(
            state
                .store
                .mail
                .drafts
                .iter()
                .find(|d| d.id == "draft-toctou-1")
                .unwrap(),
        );

        // --- Repro 2: Edit draft -> autosave starts -> close panel AFTER autosave -> delayed sync + stale hydration -> Allow ---
        let draft_pid2 = state.launch_into_new_locus_id(PanelKey::new(
            "mail.draft",
            "draft:draft-toctou-1",
        ));
        assert!(state.edit_panel_text(draft_pid2, "Edited Then Autosaved Then Closed".into()));
        assert_eq!(state.enqueue_dirty_draft_autosaves(), 1);
        state.close_panel(draft_pid2);
        assert!(!state.panels.contains_key(&draft_pid2));

        // Another stale hydration arrives while autosave sync is still delayed on the server.
        let mut stale_hydration2 = state.store.mail.clone();
        stale_hydration2.drafts = vec![initial_draft.clone()];
        state.apply_mail_hydration(stale_hydration2);
        let current2 = state
            .store
            .mail
            .drafts
            .iter()
            .find(|d| d.id == "draft-toctou-1")
            .unwrap();
        assert_eq!(current2.body_plain, "Edited Then Autosaved Then Closed");
        let fp_latest = fp_of(current2);

        // Approving with the previous fingerprint MUST FAIL and NEVER queue stale bytes.
        state.execute_agent_core_action(
            "chat-uuid-7",
            "call-2002".into(),
            "mail.send_draft",
            &format!(r#"{{"draft_id":"draft-toctou-1","_expected_fingerprint":"{fp_after_edit1}"}}"#),
        );
        match &state.effects.records().last().unwrap().effect {
            Effect::AgentCoreActionResult { ok, output_json, .. } => {
                assert!(
                    !*ok,
                    "closed-panel edit after autosave MUST block stale approval send: {output_json}"
                );
                assert!(output_json.contains("changed after approval"));
            }
            other => panic!("unexpected effect: {other:?}"),
        }
        assert!(
            !state
                .effects
                .records()
                .iter()
                .any(|r| matches!(&r.effect, Effect::MailQueueSend { .. }))
        );

        // Re-approving with the latest fingerprint sends the LATEST edited draft (never stale!).
        state.execute_agent_core_action(
            "chat-uuid-7",
            "call-2003".into(),
            "mail.send_draft",
            &format!(r#"{{"draft_id":"draft-toctou-1","_expected_fingerprint":"{fp_latest}"}}"#),
        );
        match &state.effects.records().last().unwrap().effect {
            Effect::AgentCoreActionResult { ok, output_json, .. } => {
                assert!(*ok, "re-approved latest draft must send: {output_json}");
            }
            other => panic!("unexpected effect: {other:?}"),
        }
        assert!(state.effects.records().iter().any(|r| matches!(
            &r.effect,
            Effect::MailQueueSend { draft, .. }
                if draft.id == "draft-toctou-1"
                    && draft.to == "bob@example.com"
                    && draft.body_plain == "Edited Then Autosaved Then Closed"
        )));
    }
}
