//! ShellState operations for Agent-Authored Custom Panels:
//! - Catalog hydration (`custom_panels` + revisions) and per-instance `CustomPanelSnapshot` updates
//! - Mounted custom panel inventory synchronization for `CustomPanelEngine`
//! - UI event dispatch (`Button`, `Toggle`, `Tabs`, `Card`, `Input`) and live input draft editing
//! - Safe `CoreShell` action dispatch from inside custom panels (`AutoRun` actions only;
//!   `AskApproval` actions can NEVER be silently executed by custom panel scripts).

use serde_json::json;

use crate::apps::{CustomInputDraft, PanelState};
use crate::custom_panel_model::{
    CustomNodeKind, CustomPanelMountSpec, CustomPanelSnapshot, CustomPanelsHydration, CustomUiNode,
    CustomViewport, TransientCustomPanelMeta,
};
use crate::effects::{Effect, EffectStatus};
use crate::panel::{PanelId, PanelKey, PanelWidth};
use crate::registry::{ActionGate, default_registry};
use crate::ui::NavTarget;

use super::ShellState;

fn find_input_meta_in_node(
    node: &CustomUiNode,
    target_id: &str,
) -> Option<(bool, Option<u64>, Option<u64>)> {
    if let CustomNodeKind::Input {
        input_id,
        multiline,
        on_change,
        on_submit,
        ..
    } = &node.kind
        && input_id == target_id
    {
        return Some((*multiline, *on_change, *on_submit));
    }
    for c in &node.children {
        if let Some(m) = find_input_meta_in_node(c, target_id) {
            return Some(m);
        }
    }
    None
}

fn find_input_value_in_node<'a>(node: &'a CustomUiNode, target_id: &str) -> Option<&'a str> {
    if let CustomNodeKind::Input {
        input_id, value, ..
    } = &node.kind
        && input_id == target_id
    {
        return Some(value.as_str());
    }
    for c in &node.children {
        if let Some(v) = find_input_value_in_node(c, target_id) {
            return Some(v);
        }
    }
    None
}

impl ShellState {
    pub fn register_transient_custom_panel(&mut self, meta: TransientCustomPanelMeta) {
        const MAX_TRANSIENT_META: usize = 64;
        if self.store.transient_custom_panels.len() >= MAX_TRANSIENT_META
            && !self.store.transient_custom_panels.contains_key(&meta.slug)
        {
            // Evict one closed transient metadata entry if at capacity.
            let open_transient_slugs: std::collections::HashSet<&str> = self
                .panels
                .values()
                .filter_map(|p| match &p.state {
                    PanelState::CustomPanel {
                        slug,
                        transient: true,
                        ..
                    } => Some(slug.as_str()),
                    _ => None,
                })
                .collect();
            let evict_key = self
                .store
                .transient_custom_panels
                .keys()
                .find(|k| !open_transient_slugs.contains(k.as_str()))
                .cloned();
            if let Some(k) = evict_key {
                self.store.transient_custom_panels.remove(&k);
            }
        }
        // Update default width on already-open transient instances before first snapshot.
        for panel in self.panels.values_mut() {
            if let PanelState::CustomPanel {
                slug,
                transient: true,
                ..
            } = &panel.state
                && *slug == meta.slug
                && !self.store.custom_snapshots.contains_key(&panel.id.0)
            {
                panel.max_width = PanelWidth::new(meta.default_width);
            }
        }
        self.store
            .transient_custom_panels
            .insert(meta.slug.clone(), meta);
    }

    pub fn apply_custom_panels_hydration(&mut self, hydration: CustomPanelsHydration) {
        // Update max_width on newly mounted persistent custom panels if they still use the default
        // and clean up snapshots for deleted/disabled persistent panels (preserving transient ones!).
        for panel in self.panels.values_mut() {
            if let PanelState::CustomPanel {
                slug,
                transient: false,
                ..
            } = &panel.state
                && let Some(summary) = hydration.panels.iter().find(|p| p.slug == *slug)
                && !self.store.custom_snapshots.contains_key(&panel.id.0)
            {
                panel.max_width = PanelWidth::new(summary.default_width);
            }
        }
        self.store.custom_panels = hydration;
        let active_slugs: std::collections::HashSet<&str> = self
            .store
            .custom_panels
            .panels
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.slug.as_str())
            .collect();
        let panels = &self.panels;
        let transients = &self.store.transient_custom_panels;
        self.store.custom_snapshots.retain(|pid, snap| {
            let Some(panel) = panels.get(&PanelId(*pid)) else {
                return false;
            };
            match &panel.state {
                PanelState::CustomPanel {
                    transient: true, ..
                } => transients.contains_key(&snap.slug),
                PanelState::CustomPanel {
                    transient: false, ..
                } => active_slugs.contains(snap.slug.as_str()),
                _ => false,
            }
        });
    }

    pub fn apply_custom_panel_snapshot(&mut self, snapshot: CustomPanelSnapshot) {
        let pid = PanelId(snapshot.panel_id);
        let prev_generation = self
            .store
            .custom_snapshots
            .get(&snapshot.panel_id)
            .map(|s| s.generation);
        if let Some(panel) = self.panels.get_mut(&pid)
            && let PanelState::CustomPanel {
                slug,
                list_states,
                active_list_id,
                input_drafts,
                ..
            } = &mut panel.state
            && *slug == snapshot.slug
        {
            // Sync per-ID ListState map so multiple ListViews never collapse into the first one,
            // preserving whichever ListView is currently active when it still exists.
            let mut active_list_ids = std::collections::HashSet::new();
            let mut first_id: Option<String> = None;
            for b in &snapshot.bricks {
                if let crate::custom_panel_model::CustomPanelBrick::ListView(def) = b {
                    if first_id.is_none() {
                        first_id = Some(def.id.clone());
                    }
                    active_list_ids.insert(def.id.clone());
                    let entry = list_states.entry(def.id.clone()).or_insert_with(|| {
                        crate::listview::ListState::new(def.id.clone(), def.placeholder.clone())
                    });
                    entry.id = def.id.clone();
                    entry.placeholder = def.placeholder.clone();
                    entry.columns = def.columns.clone();
                }
            }
            list_states.retain(|id, _| active_list_ids.contains(id));
            if active_list_id
                .as_ref()
                .is_none_or(|id| !active_list_ids.contains(id))
            {
                *active_list_id = first_id;
            }

            // Reconcile input drafts cleanly using the pending-echo FIFO and origin generation:
            // - On VM reload/remount (generation change, or a draft stamped with any retired
            //   generation even after disable/Unmounted->re-enable), drop stale drafts immediately!
            // - If snapshot matches `draft.base`, keep the draft (unrelated re-render before echo).
            // - If snapshot matches an entry in `pending_echoes` (delayed echo of an earlier
            //   keystroke), advance `base` and drain up through that echo; drop the draft only
            //   once `pending_echoes` is drained and `js_val == draft.value`.
            // - Otherwise JS explicitly reset or transformed the input -> drop the draft so JS wins!
            if prev_generation.is_some_and(|g| g != snapshot.generation) {
                input_drafts.clear();
            } else {
                input_drafts.retain(|input_id, draft| {
                    if draft.generation != snapshot.generation {
                        return false;
                    }
                    let js_val = snapshot.bricks.iter().find_map(|b| match b {
                        crate::custom_panel_model::CustomPanelBrick::Custom(n) => {
                            find_input_value_in_node(n, input_id)
                        }
                        _ => None,
                    });
                    let Some(v) = js_val else {
                        return false;
                    };
                    if v == draft.base.as_str() {
                        return true;
                    }
                    if let Some(pos) = draft.pending_echoes.iter().position(|p| p == v) {
                        for _ in 0..=pos {
                            draft.pending_echoes.pop_front();
                        }
                        draft.base = v.to_string();
                        return !(draft.pending_echoes.is_empty() && v == draft.value.as_str());
                    }
                    if draft.pending_echoes.is_empty() && v == draft.value.as_str() {
                        return false;
                    }
                    false
                });
            }
            self.store.custom_snapshots.insert(snapshot.panel_id, snapshot);
        }
    }

    pub fn apply_custom_panel_unmounted(&mut self, panel_id: u64) {
        self.store.custom_snapshots.remove(&panel_id);
        if let Some(panel) = self.panels.get_mut(&PanelId(panel_id))
            && let PanelState::CustomPanel { input_drafts, .. } = &mut panel.state
        {
            input_drafts.clear();
        }
    }

    pub fn apply_custom_panel_audit(
        &mut self,
        slug: String,
        op: String,
        detail: String,
        ok: bool,
    ) {
        let status = if ok {
            EffectStatus::Applied
        } else {
            EffectStatus::Failed(detail.clone())
        };
        self.effects.record_audit(
            Effect::CustomPanelAudit { slug, op, detail },
            status,
        );
    }

    pub fn apply_custom_panel_effect_outcome(
        &mut self,
        effect_id: Option<u64>,
        ok: bool,
        message: String,
    ) {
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
            crate::ui::Tone::Alert,
            "Inspect",
            super::GlobalAlertAction::OpenEffects {
                focus_effect_id: effect_id,
            },
            effect_id,
        );
    }

    /// Computes all currently open `PanelState::CustomPanel` instances so `CustomPanelEngine`
    /// can mount new instances, update viewports, and unmount closed ones.
    pub fn open_custom_panel_mounts(
        &self,
        platform: &str,
        posture: &str,
    ) -> Vec<CustomPanelMountSpec> {
        let mut mounts = Vec::new();
        for locus in &self.loci {
            for (is_main, h) in locus.all_hierarchies() {
                for &pid in &h.panels {
                    let Some(panel) = self.panels.get(&pid) else {
                        continue;
                    };
                    if let PanelState::CustomPanel {
                        slug,
                        transient,
                        arg,
                        ..
                    } = &panel.state
                    {
                        let width_units = if !is_main || posture != "desktop" {
                            4
                        } else {
                            panel.max_width.units()
                        };
                        let compact = width_units <= 4 || posture == "fold_cover";
                        mounts.push(CustomPanelMountSpec {
                            panel_id: pid.0,
                            slug: slug.clone(),
                            transient: *transient,
                            arg: arg.clone(),
                            viewport: CustomViewport {
                                platform: platform.to_string(),
                                posture: posture.to_string(),
                                width_units,
                                compact,
                            },
                        });
                    }
                }
            }
        }
        mounts.sort_by_key(|m| m.panel_id);
        mounts
    }

    /// Switches the active `ListView` inside a multi-list `PanelState::CustomPanel` and
    /// optionally enforces the originating snapshot `generation`. Returns `false` if the panel is
    /// a `CustomPanel` and either `generation` is stale (`0` or mismatch) OR `list_id` does not
    /// exist on the panel — preventing stale UI clicks from misfiring onto another list or new VM.
    pub fn activate_custom_panel_list(
        &mut self,
        panel_id: PanelId,
        list_id: &str,
        expected_generation: Option<u64>,
    ) -> bool {
        let is_custom = matches!(
            self.panels.get(&panel_id).map(|p| &p.state),
            Some(PanelState::CustomPanel { .. })
        );
        if !is_custom {
            return true;
        }
        if let Some(exp_gen) = expected_generation {
            let live_gen = self
                .store
                .custom_snapshots
                .get(&panel_id.0)
                .map(|s| s.generation)
                .unwrap_or(0);
            if exp_gen == 0 || live_gen != exp_gen {
                return false;
            }
        }
        self.panels
            .get_mut(&panel_id)
            .is_some_and(|p| p.activate_custom_list(list_id))
    }

    /// Dispatches a Tier-2 interactive control callback (`Button`, `Toggle`, `Tabs`, `Card`, `Input`),
    /// enforcing that `expected_generation` matches the live rendered snapshot generation (dropping
    /// stale widget callbacks emitted before a hot-reload).
    pub fn dispatch_custom_panel_event(
        &mut self,
        panel_id: PanelId,
        expected_generation: u64,
        callback_id: u64,
        payload_json: String,
    ) -> bool {
        if expected_generation == 0 {
            return false;
        }
        let Some(slug) = self.panels.get(&panel_id).and_then(|p| match &p.state {
            PanelState::CustomPanel { slug, .. } => Some(slug.clone()),
            _ => None,
        }) else {
            return false;
        };
        let Some(live_gen) = self
            .store
            .custom_snapshots
            .get(&panel_id.0)
            .map(|s| s.generation)
        else {
            return false;
        };
        if live_gen != expected_generation {
            return false;
        }
        self.effects.push(Effect::CustomPanelEvent {
            panel_id: panel_id.0,
            slug,
            generation: expected_generation,
            callback_id,
            payload_json,
        });
        true
    }

    /// Emits `ListView.onSelect` for a `PanelState::CustomPanel`'s ACTIVE `ListView` only,
    /// using the resolved visible cursor key (never a stale/filtered-out raw key or another list's
    /// callback).
    pub(super) fn emit_custom_panel_list_select(&mut self, panel_id: PanelId) {
        let Some((slug, list_id, marked, resolved_key, cb_id, generation)) =
            self.panels.get(&panel_id).and_then(|p| match &p.state {
                PanelState::CustomPanel {
                    slug,
                    list_states,
                    active_list_id,
                    ..
                } => {
                    let id = active_list_id.as_ref()?;
                    let ls = list_states.get(id)?;
                    let snap = self.store.custom_snapshots.get(&panel_id.0)?;
                    let cb_id = snap.bricks.iter().find_map(|b| match b {
                        crate::custom_panel_model::CustomPanelBrick::ListView(def)
                            if def.id == *id =>
                        {
                            def.on_select
                        }
                        _ => None,
                    })?;
                    let (rows, tags) =
                        p.list_source(&self.store, &self.effects, &self.history)?;
                    let resolved_key = ls.cursor_key_resolved(&rows, &tags)?;
                    Some((
                        slug.clone(),
                        id.clone(),
                        ls.marks.iter().cloned().collect::<Vec<_>>(),
                        resolved_key,
                        cb_id,
                        snap.generation,
                    ))
                }
                _ => None,
            })
        else {
            return;
        };
        self.effects.push(Effect::CustomPanelEvent {
            panel_id: panel_id.0,
            slug,
            generation,
            callback_id: cb_id,
            payload_json: json!({
                "list_id": list_id,
                "key": resolved_key,
                "marked": marked,
            })
            .to_string(),
        });
    }

    /// Updates a Tier-2 `CustomNodeKind::Input` draft immediately in `ShellState` and emits
    /// `Effect::CustomPanelEvent` when `on_change` is bound. Enforces `expected_generation` so
    /// stale widgets from a pre-reload VM cannot dispatch into a newly loaded VM.
    pub fn set_custom_panel_input(
        &mut self,
        panel_id: PanelId,
        expected_generation: u64,
        input_id: &str,
        value: String,
        on_change: Option<u64>,
    ) -> bool {
        const MAX_PENDING_ECHOES: usize = 64;
        if expected_generation == 0 {
            return false;
        }
        let Some((live_gen, snapshot_js_val)) =
            self.store.custom_snapshots.get(&panel_id.0).map(|snap| {
                let val = snap
                    .bricks
                    .iter()
                    .find_map(|b| match b {
                        crate::custom_panel_model::CustomPanelBrick::Custom(n) => {
                            find_input_value_in_node(n, input_id).map(str::to_string)
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                (snap.generation, val)
            })
        else {
            return false;
        };
        if live_gen != expected_generation {
            return false;
        }
        let Some(panel) = self.panels.get_mut(&panel_id) else {
            return false;
        };
        let PanelState::CustomPanel {
            slug, input_drafts, ..
        } = &mut panel.state
        else {
            return false;
        };
        let slug = slug.clone();
        let entry = input_drafts
            .entry(input_id.to_string())
            .or_insert_with(|| CustomInputDraft {
                generation: expected_generation,
                value: String::new(),
                base: snapshot_js_val,
                pending_echoes: std::collections::VecDeque::new(),
            });
        entry.generation = expected_generation;
        entry.value = value.clone();
        if let Some(cb_id) = on_change {
            if entry.pending_echoes.len() >= MAX_PENDING_ECHOES {
                entry.pending_echoes.pop_front();
            }
            entry.pending_echoes.push_back(value.clone());
            self.effects.push(Effect::CustomPanelEvent {
                panel_id: panel_id.0,
                slug,
                generation: expected_generation,
                callback_id: cb_id,
                payload_json: json!({ "input_id": input_id, "value": value }).to_string(),
            });
        }
        true
    }

    /// Returns `(multiline, on_change, on_submit)` for an `Input` node in the current snapshot.
    pub fn custom_panel_input_meta(
        &self,
        panel_id: PanelId,
        input_id: &str,
    ) -> Option<(bool, Option<u64>, Option<u64>)> {
        let snap = self.store.custom_snapshots.get(&panel_id.0)?;
        for b in &snap.bricks {
            if let crate::custom_panel_model::CustomPanelBrick::Custom(n) = b
                && let Some(m) = find_input_meta_in_node(n, input_id)
            {
                return Some(m);
            }
        }
        None
    }

    /// Dispatches `on_submit` (if bound) for a Tier-2 `Input` node with its current draft value,
    /// enforcing `expected_generation` and clearing the local draft so JS can reset cleanly.
    pub fn submit_custom_panel_input(
        &mut self,
        panel_id: PanelId,
        expected_generation: u64,
        input_id: &str,
    ) -> bool {
        if expected_generation == 0 {
            return false;
        }
        let Some(live_gen) = self
            .store
            .custom_snapshots
            .get(&panel_id.0)
            .map(|s| s.generation)
        else {
            return false;
        };
        if live_gen != expected_generation {
            return false;
        }
        let Some((_, _, Some(cb_id))) = self.custom_panel_input_meta(panel_id, input_id) else {
            return false;
        };
        let value = self.custom_panel_input_value(panel_id, input_id);
        if let Some(panel) = self.panels.get_mut(&panel_id)
            && let PanelState::CustomPanel { input_drafts, .. } = &mut panel.state
        {
            input_drafts.remove(input_id);
        }
        self.dispatch_custom_panel_event(
            panel_id,
            expected_generation,
            cb_id,
            json!({ "input_id": input_id, "value": value }).to_string(),
        )
    }

    /// Reads the current value of a Tier-2 `CustomNodeKind::Input` (draft override or snapshot value).
    pub fn custom_panel_input_value(&self, panel_id: PanelId, input_id: &str) -> String {
        if let Some(panel) = self.panels.get(&panel_id)
            && let PanelState::CustomPanel { input_drafts, .. } = &panel.state
            && let Some(draft) = input_drafts.get(input_id)
        {
            return draft.value.clone();
        }
        if let Some(snap) = self.store.custom_snapshots.get(&panel_id.0) {
            for b in &snap.bricks {
                if let crate::custom_panel_model::CustomPanelBrick::Custom(n) = b
                    && let Some(v) = find_input_value_in_node(n, input_id)
                {
                    return v.to_string();
                }
            }
        }
        String::new()
    }

    /// Executes a panel navigation directive emitted by JS (`panel.openChild`, `panel.preview`,
    /// `panel.closeSelf`).
    pub fn apply_custom_panel_nav(
        &mut self,
        panel_id: PanelId,
        kind: &str,
        arg: &str,
        label: &str,
        placement: &str,
    ) {
        if placement == "close_self" {
            self.close_panel_preserving_terminals(panel_id);
            return;
        }
        let title = if label.is_empty() {
            self.make_pill_ref_for_key(&PanelKey::new(kind, arg)).title
        } else {
            label.to_string()
        };
        match placement {
            "preview" => {
                self.open_child_from(panel_id, NavTarget::new(kind, arg, title), true);
            }
            "child" => {
                self.open_child_from(panel_id, NavTarget::new(kind, arg, title), false);
            }
            "sidebar" => {
                self.launch_into_sidebar(PanelKey::new(kind, arg), true);
            }
            "new_locus" => {
                self.launch_into_new_locus(PanelKey::new(kind, arg));
            }
            _ => {
                self.open_child_from(panel_id, NavTarget::new(kind, arg, title), false);
            }
        }
    }

    /// Executes a synchronous `CoreShell` `AppRegistry` action invoked from custom panel JS
    /// (`actions.call(name, input)`). Strictly enforces `ActionGate::AutoRun` so a custom panel
    /// can NEVER silently bypass `AskApproval` actions (e.g. `mail.send_draft`, `mail.permanent_delete`).
    pub fn execute_custom_panel_core_action(
        &mut self,
        request_id: u64,
        panel_id: PanelId,
        action_name: &str,
        input_json: &str,
    ) -> Option<crate::mail_model::MailDraftRecord> {
        let Some(spec) = default_registry().action(action_name) else {
            self.effects.push(Effect::CustomPanelCoreActionResult {
                request_id,
                ok: false,
                output_json: format!("Unknown action '{action_name}'"),
            });
            return None;
        };
        if spec.gate == ActionGate::AskApproval {
            self.effects.push(Effect::CustomPanelCoreActionResult {
                request_id,
                ok: false,
                output_json: format!(
                    "Action '{action_name}' requires interactive user approval and cannot be auto-run directly from a custom panel"
                ),
            });
            return None;
        }
        let (ok, output_json, saved_draft) =
            self.run_core_action_from_panel(Some(panel_id), action_name, input_json);
        self.effects.push(Effect::CustomPanelCoreActionResult {
            request_id,
            ok,
            output_json,
        });
        saved_draft
    }

    /// Closes all mounted instances of a deleted or disabled persistent custom panel `slug`.
    pub fn close_custom_panels_by_slug(&mut self, slug: &str) {
        let ids: Vec<PanelId> = self
            .panels
            .iter()
            .filter_map(|(&pid, p)| match &p.state {
                PanelState::CustomPanel {
                    slug: s,
                    transient: false,
                    ..
                } if s == slug => Some(pid),
                _ => None,
            })
            .collect();
        for pid in ids {
            self.store.custom_snapshots.remove(&pid.0);
            self.close_panel_preserving_terminals(pid);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::custom_panel_model::{
        CustomListDef, CustomListRowDef, CustomNodeKind, CustomPanelActionDef, CustomPanelBrick,
        CustomPanelCapability, CustomPanelSnapshot, CustomPanelSummary, CustomPanelsHydration,
        CustomStyle, CustomUiNode, validate_custom_panel_slug,
    };
    use crate::effects::Effect;
    use crate::listview::FilterTagDef;
    use crate::panel::PanelKey;
    use crate::ui::{Brick, Tone};

    use super::ShellState;

    #[test]
    fn custom_panel_slug_validation_and_launcher_and_snapshot_flow() {
        assert!(validate_custom_panel_slug("mail_digest").is_ok());
        assert!(validate_custom_panel_slug("gh-prs-2").is_ok());
        assert!(validate_custom_panel_slug("panels").is_err());
        assert!(validate_custom_panel_slug("Upper").is_err());
        assert!(validate_custom_panel_slug("-bad").is_err());

        let mut state = ShellState::demo();
        state.apply_custom_panels_hydration(CustomPanelsHydration {
            panels: vec![CustomPanelSummary {
                slug: "mail_digest".into(),
                title: "Mail Digest".into(),
                subtitle: "Unread summary".into(),
                description: "Custom digest".into(),
                kind_label: "Custom".into(),
                default_width: 6,
                launcher_visible: true,
                capabilities: vec![
                    CustomPanelCapability::SqlRead,
                    CustomPanelCapability::Kv,
                    CustomPanelCapability::Actions,
                ],
                version: 1,
                enabled: true,
                last_error: None,
                created_ms: 1,
                updated_ms: 1,
            }],
            details: vec![],
        });

        // Dynamic Launcher discovers `custom.mail_digest`.
        state.launcher_query = "digest".into();
        let results = state.launcher_results();
        assert!(
            results
                .iter()
                .any(|item| item.template.key == PanelKey::new("custom.mail_digest", ""))
        );

        // Open custom panel into new locus & apply snapshot with Tier-1 ListView + Tier-2 Input.
        state.launch_into_new_locus(PanelKey::new("custom.mail_digest", ""));
        let pid = state.focused_panel_id().unwrap();
        let mounts = state.open_custom_panel_mounts("macos", "desktop");
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].slug, "mail_digest");

        state.apply_custom_panel_snapshot(CustomPanelSnapshot {
            panel_id: pid.0,
            slug: "mail_digest".into(),
            arg: String::new(),
            generation: 1,
            version: 1,
            title: "Mail Digest".into(),
            about: "Live unread counts".into(),
            width_units: 6,
            bricks: vec![
                CustomPanelBrick::Header {
                    title: "Mail Digest".into(),
                    stats: vec![],
                },
                CustomPanelBrick::Custom(CustomUiNode::container(
                    CustomNodeKind::Column,
                    CustomStyle::default(),
                    vec![CustomUiNode::leaf(CustomNodeKind::Input {
                        input_id: "q".into(),
                        value: "initial".into(),
                        placeholder: "Type…".into(),
                        multiline: false,
                        on_change: Some(77),
                        on_submit: None,
                    })],
                )),
                CustomPanelBrick::ListView(CustomListDef {
                    id: "senders".into(),
                    placeholder: "Filter senders…".into(),
                    columns: vec![],
                    tags: vec![FilterTagDef::boolean("vip", "VIP senders")],
                    rows: vec![
                        CustomListRowDef {
                            key: "s1".into(),
                            title: "Elena".into(),
                            subtitle: "3 unread".into(),
                            meta: "now".into(),
                            badge: None,
                            unread: true,
                            starred: false,
                            checked: None,
                            cells: vec![],
                            bool_tags: vec!["vip".into()],
                            field_tags: HashMap::new(),
                            search_blob: "Elena".into(),
                            target: None,
                        },
                        CustomListRowDef {
                            key: "s2".into(),
                            title: "Bob".into(),
                            subtitle: "1 unread".into(),
                            meta: "1h".into(),
                            badge: None,
                            unread: false,
                            starred: false,
                            checked: None,
                            cells: vec![],
                            bool_tags: vec![],
                            field_tags: HashMap::new(),
                            search_blob: "Bob".into(),
                            target: None,
                        },
                    ],
                    on_open: Some(88),
                    on_select: None,
                }),
            ],
            actions: vec![CustomPanelActionDef {
                id: "refresh".into(),
                label: "Refresh".into(),
                shortcut: Some("r".into()),
                tone: Tone::Neutral,
                enabled: true,
                description: "Refresh counts".into(),
                callback_id: 99,
            }],
            sql_queries: vec![],
            error: None,
        });

        // Native Rust ListView @tag filtering works at 120fps without JS!
        state.set_list_filter_text(pid, "@vip".into());
        let view = state.panel_view(pid).unwrap();
        let lv = view
            .document
            .bricks
            .iter()
            .find_map(|b| match b {
                Brick::ListView(m) => Some(m),
                _ => None,
            })
            .expect("ListView brick missing");
        assert_eq!(lv.rows.len(), 1);
        assert_eq!(lv.rows[0].title, "Elena");

        // Live input draft overlays immediately and emits CustomPanelEvent.
        state.set_custom_panel_input(pid, 1, "q", "updated".into(), Some(77));
        assert_eq!(state.custom_panel_input_value(pid, "q"), "updated");
        assert!(state.effects.recorded().iter().any(|e| matches!(
            e,
            Effect::CustomPanelEvent {
                generation: 1,
                callback_id: 77,
                ..
            }
        )));
        // Stale generation (0 or mismatched) MUST be dropped without mutating draft or emitting effects.
        assert!(!state.dispatch_custom_panel_event(pid, 0, 77, "{}".into()));
        assert!(!state.dispatch_custom_panel_event(pid, 99, 77, "{}".into()));
        assert!(!state.set_custom_panel_input(pid, 99, "q", "stale".into(), Some(77)));
        assert_eq!(state.custom_panel_input_value(pid, "q"), "updated");

        // Custom panel cannot bypass AskApproval actions (`mail.send_draft`).
        state.execute_custom_panel_core_action(1, pid, "mail.send_draft", r#"{"draft_id":"d1"}"#);
        assert!(state.effects.recorded().iter().any(|e| matches!(
            e,
            Effect::CustomPanelCoreActionResult {
                request_id: 1,
                ok: false,
                ..
            }
        )));
    }

    #[test]
    fn custom_panel_input_draft_reconciliation_multi_listview_and_open_select_events() {
        let mut state = ShellState::demo();
        state.apply_custom_panels_hydration(CustomPanelsHydration {
            panels: vec![CustomPanelSummary {
                slug: "multi".into(),
                title: "Multi".into(),
                subtitle: String::new(),
                description: String::new(),
                kind_label: "Custom".into(),
                default_width: 6,
                launcher_visible: true,
                capabilities: CustomPanelCapability::DEFAULT_SET.to_vec(),
                version: 1,
                enabled: true,
                last_error: None,
                created_ms: 1,
                updated_ms: 1,
            }],
            details: vec![],
        });
        state.launch_into_new_locus(PanelKey::new("custom.multi", ""));
        let pid = state.focused_panel_id().unwrap();

        let make_row = |key: &str, title: &str| CustomListRowDef {
            key: key.into(),
            title: title.into(),
            subtitle: String::new(),
            meta: String::new(),
            badge: None,
            unread: false,
            starred: false,
            checked: None,
            cells: vec![],
            bool_tags: vec![],
            field_tags: HashMap::new(),
            search_blob: title.into(),
            target: None,
        };

        let make_snap = |generation: u64, input_val: &str| CustomPanelSnapshot {
            panel_id: pid.0,
            slug: "multi".into(),
            arg: String::new(),
            generation,
            version: 1,
            title: "Multi".into(),
            about: String::new(),
            width_units: 6,
            bricks: vec![
                CustomPanelBrick::Custom(CustomUiNode::leaf(CustomNodeKind::Input {
                    input_id: "note".into(),
                    value: input_val.into(),
                    placeholder: "Type…".into(),
                    multiline: false,
                    on_change: Some(10),
                    on_submit: Some(11),
                })),
                CustomPanelBrick::ListView(CustomListDef {
                    id: "first".into(),
                    placeholder: "Filter first".into(),
                    columns: vec![],
                    tags: vec![],
                    rows: vec![make_row("a1", "Alpha One"), make_row("a2", "Alpha Two")],
                    on_open: Some(20),
                    on_select: None, // Intentionally NONE to prove list B's onSelect is NEVER stolen!
                }),
                CustomPanelBrick::ListView(CustomListDef {
                    id: "second".into(),
                    placeholder: "Filter second".into(),
                    columns: vec![],
                    tags: vec![],
                    rows: vec![make_row("b1", "Beta One"), make_row("b2", "Beta Two")],
                    on_open: Some(30),
                    on_select: Some(31),
                }),
            ],
            actions: vec![],
            sql_queries: vec![],
            error: None,
        };

        state.apply_custom_panel_snapshot(make_snap(3, "initial"));

        // 1) Two ListViews render distinct rows and view carries origin generation 3.
        let view = state.panel_view(pid).unwrap();
        assert_eq!(view.custom_panel_generation, 3);
        let lvs: Vec<_> = view
            .document
            .bricks
            .iter()
            .filter_map(|b| match b {
                Brick::ListView(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(lvs.len(), 2);
        assert_eq!(lvs[0].rows[0].title, "Alpha One");
        assert_eq!(lvs[1].rows[0].title, "Beta One");

        // 2) Moving/clicking in first list (no onSelect) MUST NOT steal second list's onSelect (31)!
        state.effects.clear_pending();
        state.move_focused_selection(1, false);
        assert!(
            !state.effects.recorded().iter().any(|e| matches!(
                e,
                Effect::CustomPanelEvent {
                    callback_id: 31,
                    ..
                }
            )),
            "first list without onSelect MUST NEVER fire second list's onSelect callback"
        );
        state.trigger_primary_open();
        assert!(state.effects.recorded().iter().any(|e| matches!(
            e,
            Effect::CustomPanelEvent {
                generation: 3,
                callback_id: 20,
                ..
            }
        )));

        // 3) Clicking/filtering/opening in SECOND list routes exclusively to second list (31 & 30),
        //    leaves first list intact, and persists active_list_id across snapshot refreshes!
        state.effects.clear_pending();
        // Stale generation click on second list is dropped!
        state.click_listview_row_in_list(pid, Some("second"), Some(2), "b2", false, false, true);
        assert!(
            !state.effects.recorded().iter().any(|e| matches!(
                e,
                Effect::CustomPanelEvent {
                    callback_id: 30 | 31,
                    ..
                }
            )),
            "stale generation list click must be dropped"
        );

        // Live generation click + double-click on second list fires 31 (onSelect) & 30 (onOpen) for b2!
        state.click_listview_row_in_list(pid, Some("second"), Some(3), "b2", false, false, true);
        assert!(state.effects.recorded().iter().any(|e| matches!(
            e,
            Effect::CustomPanelEvent {
                generation: 3,
                callback_id: 31,
                payload_json,
                ..
            } if payload_json.contains("\"b2\"") && payload_json.contains("\"second\"")
        )));
        assert!(state.effects.recorded().iter().any(|e| matches!(
            e,
            Effect::CustomPanelEvent {
                generation: 3,
                callback_id: 30,
                payload_json,
                ..
            } if payload_json.contains("\"b2\"") && payload_json.contains("\"second\"")
        )));
        // Filtering while second list is active filters ONLY second list; snapshot refresh keeps it active!
        state.set_list_filter_text(pid, "Two".into());
        state.apply_custom_panel_snapshot(make_snap(3, "initial"));
        let view2 = state.panel_view(pid).unwrap();
        let lvs2: Vec<_> = view2
            .document
            .bricks
            .iter()
            .filter_map(|b| match b {
                Brick::ListView(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(lvs2[0].rows.len(), 2, "first list must remain unfiltered");
        assert_eq!(lvs2[1].rows.len(), 1, "second list filter must stay independent");
        assert_eq!(lvs2[1].rows[0].title, "Beta Two");

        // 4) Input draft delayed-echo FIFO reconciliation:
        //    Type a -> ab -> abc while base="initial"; delayed JS echoes "a" then "ab" MUST NOT
        //    rewind newer user draft "abc" / "abcd"! Explicit JS reset ("") still drops draft!
        assert!(state.set_custom_panel_input(pid, 3, "note", "a".into(), Some(10)));
        assert!(state.set_custom_panel_input(pid, 3, "note", "ab".into(), Some(10)));
        assert!(state.set_custom_panel_input(pid, 3, "note", "abc".into(), Some(10)));
        assert_eq!(state.custom_panel_input_value(pid, "note"), "abc");

        // Unrelated snapshot still carrying base "initial" keeps "abc".
        state.apply_custom_panel_snapshot(make_snap(3, "initial"));
        assert_eq!(state.custom_panel_input_value(pid, "note"), "abc");

        // Delayed echo "a" arrives -> advances base to "a", MUST keep draft "abc"!
        state.apply_custom_panel_snapshot(make_snap(3, "a"));
        assert_eq!(
            state.custom_panel_input_value(pid, "note"),
            "abc",
            "delayed echo 'a' must NOT drop newer draft 'abc'"
        );

        // User keeps typing "abcd", then delayed echo "ab" arrives -> MUST keep "abcd"!
        assert!(state.set_custom_panel_input(pid, 3, "note", "abcd".into(), Some(10)));
        state.apply_custom_panel_snapshot(make_snap(3, "ab"));
        assert_eq!(
            state.custom_panel_input_value(pid, "note"),
            "abcd",
            "delayed echo 'ab' must NOT drop newer draft 'abcd'"
        );

        // Explicit JS reset to "" (not in base or pending FIFO) -> draft drops cleanly!
        state.apply_custom_panel_snapshot(make_snap(3, ""));
        assert_eq!(state.custom_panel_input_value(pid, "note"), "");

        // Typing + submit clears local draft immediately too; stale generation submit fails!
        assert!(state.set_custom_panel_input(pid, 3, "note", "submit-me".into(), None));
        assert!(!state.submit_custom_panel_input(pid, 2, "note"));
        assert!(state.submit_custom_panel_input(pid, 3, "note"));
        assert_eq!(state.custom_panel_input_value(pid, "note"), "");

        // 5) Unmount -> remount (disable/re-enable) MUST clear retired drafts even when both
        //    generations start with value=""!
        state.apply_custom_panel_snapshot(make_snap(3, ""));
        assert!(state.set_custom_panel_input(pid, 3, "note", "abc".into(), Some(10)));
        assert_eq!(state.custom_panel_input_value(pid, "note"), "abc");
        state.apply_custom_panel_unmounted(pid.0);
        state.apply_custom_panel_snapshot(make_snap(4, ""));
        assert_eq!(
            state.custom_panel_input_value(pid, "note"),
            "",
            "retired draft 'abc' from gen 3 MUST NOT survive Unmounted -> gen 4 remount"
        );

        // 6) Resolved visible cursor on Enter immediately after mount (before any arrow key),
        //    after filtering out the previously selected row, on empty filtered list, AND
        //    rejecting queued clicks on rows removed from the snapshot!
        state.launch_into_new_locus(PanelKey::new("custom.multi", "cursor-test"));
        let cpid = state.focused_panel_id().unwrap();
        let make_cursor_snap = |rows_a: Vec<CustomListRowDef>| CustomPanelSnapshot {
            panel_id: cpid.0,
            slug: "multi".into(),
            arg: "cursor-test".into(),
            generation: 10,
            version: 1,
            title: "Cursor Test".into(),
            about: String::new(),
            width_units: 6,
            bricks: vec![CustomPanelBrick::ListView(CustomListDef {
                id: "first".into(),
                placeholder: "Filter".into(),
                columns: vec![],
                tags: vec![],
                rows: rows_a,
                on_open: Some(200),
                on_select: Some(201),
            })],
            actions: vec![],
            sql_queries: vec![],
            error: None,
        };
        state.apply_custom_panel_snapshot(make_cursor_snap(vec![
            make_row("a1", "Alpha One"),
            make_row("a2", "Alpha Two"),
        ]));

        // Immediate Enter before any movement MUST resolve first visible row "a1" (NOT null)!
        let before = state.effects.recorded().len();
        state.trigger_primary_open();
        let after_first_enter = &state.effects.recorded()[before..];
        assert!(
            after_first_enter.iter().any(|e| matches!(
                e,
                Effect::CustomPanelEvent {
                    callback_id: 200,
                    payload_json,
                    ..
                } if payload_json.contains("\"key\":\"a1\"")
            )),
            "first Enter after mount must resolve visible row 'a1', got: {after_first_enter:?}"
        );

        // Filter out "a1" -> visible row is "a2" -> Enter MUST resolve "a2" (NOT stale "a1")!
        state.set_list_filter_text(cpid, "Two".into());
        let before = state.effects.recorded().len();
        state.trigger_primary_open();
        let after_filtered_enter = &state.effects.recorded()[before..];
        assert!(
            after_filtered_enter.iter().any(|e| matches!(
                e,
                Effect::CustomPanelEvent {
                    callback_id: 200,
                    payload_json,
                    ..
                } if payload_json.contains("\"key\":\"a2\"")
            )),
            "Enter after filtering out 'a1' must resolve highlighted 'a2', got: {after_filtered_enter:?}"
        );

        // Filter to 0 visible rows -> Enter MUST NOT fire onOpen!
        state.set_list_filter_text(cpid, "NO_MATCH_ZZZ".into());
        let before = state.effects.recorded().len();
        state.trigger_primary_open();
        let after_empty_enter = &state.effects.recorded()[before..];
        assert!(
            !after_empty_enter.iter().any(|e| matches!(
                e,
                Effect::CustomPanelEvent {
                    callback_id: 200,
                    ..
                }
            )),
            "Enter on 0 visible rows must suppress list.open, got: {after_empty_enter:?}"
        );

        // Select "a2", then remove "a2" in next snapshot -> queued click on removed "a2" MUST NOT fire!
        state.list_filter_clear(cpid);
        state.click_listview_row_in_list(cpid, Some("first"), Some(10), "a2", false, false, false);
        state.apply_custom_panel_snapshot(make_cursor_snap(vec![make_row("a1", "Alpha One")]));
        let before = state.effects.recorded().len();
        state.click_listview_row_in_list(cpid, Some("first"), Some(10), "a2", false, false, true);
        let after_removed_click = &state.effects.recorded()[before..];
        assert!(
            !after_removed_click.iter().any(|e| matches!(
                e,
                Effect::CustomPanelEvent {
                    callback_id: 200 | 201,
                    ..
                }
            )),
            "click on removed row 'a2' must be rejected even if raw cursor still held 'a2': {after_removed_click:?}"
        );
    }

    #[test]
    fn transient_panel_stays_out_of_registry_launcher_and_handles_restart_cleanly() {
        let mut state = ShellState::demo();
        state.register_transient_custom_panel(crate::custom_panel_model::TransientCustomPanelMeta {
            slug: "q3-spend".into(),
            title: "Q3 Spend".into(),
            kind_label: "Transient".into(),
            default_width: 7,
            capabilities: vec![CustomPanelCapability::SqlRead],
        });

        // Transient panels MUST NOT appear in Custom Panels registry or default Launcher catalog!
        let (reg_rows, _) = crate::apps::custom_panels::panels_list_source(&state.store);
        assert!(
            reg_rows.iter().all(|r| r.key != "q3-spend"),
            "transient panel must not appear in persistent custom panels registry"
        );
        let default_launcher = state.launcher_results();
        assert!(
            default_launcher
                .iter()
                .all(|i| i.template.key.kind != "custom.transient.q3-spend"),
            "closed transient panel must not pollute launcher catalog"
        );

        // Open transient panel -> mounts with transient=true, eyebrow=TRANSIENT, no "Code" action.
        state.launch_into_new_locus(PanelKey::new("custom.transient.q3-spend", ""));
        let tpid = state.focused_panel_id().unwrap();
        let mounts = state.open_custom_panel_mounts("macos", "desktop");
        assert!(
            mounts
                .iter()
                .any(|m| m.panel_id == tpid.0 && m.slug == "q3-spend" && m.transient),
            "mount spec must carry transient=true"
        );
        state.apply_custom_panel_snapshot(CustomPanelSnapshot {
            panel_id: tpid.0,
            slug: "q3-spend".into(),
            arg: String::new(),
            generation: 1,
            version: 1,
            title: "Q3 Spend".into(),
            about: "Temporary breakdown".into(),
            width_units: 7,
            bricks: vec![],
            actions: vec![],
            sql_queries: vec![],
            error: None,
        });
        // Persistent DB hydration MUST NOT evict the live transient snapshot!
        state.apply_custom_panels_hydration(CustomPanelsHydration::default());
        assert!(state.store.custom_snapshots.contains_key(&tpid.0));

        let view = state.panel_view(tpid).unwrap();
        assert_eq!(view.eyebrow, "TRANSIENT");
        assert!(
            !view.actions.iter().any(|a| a.id == "custom_panel.inspect"),
            "transient panels must not offer persistent Code inspection"
        );
        assert!(
            view.sql_queries.is_empty(),
            "transient panel context must not query custom_panels table"
        );

        // Opening an expired transient slug (e.g. from an old chat link after restart) renders a
        // clear expired message rather than crashing or referencing superapp.db.
        state.launch_into_new_locus(PanelKey::new("custom.transient.expired-one", ""));
        let epid = state.focused_panel_id().unwrap();
        let eview = state.panel_view(epid).unwrap();
        assert_eq!(eview.eyebrow, "TRANSIENT");
        assert!(
            eview.document.bricks.iter().any(|b| matches!(
                b,
                Brick::Text(runs) if runs.iter().any(|r| r.content.contains("no longer in memory"))
            )),
            "expired transient panel must explain restart expiration cleanly"
        );
    }

    #[test]
    fn panel_link_focuses_existing_or_opens_child_and_blocks_mail_sources() {
        let mut state = ShellState::demo();
        // Locus 0 already has `mail.inbox:primary` open! Capture its PanelId.
        let inbox_pid = state
            .find_existing_by_key(&PanelKey::new("mail.inbox", "primary"))
            .expect("demo inbox open")
            .panel_id;

        // Open an Agent Chat in a new Locus (Locus 1).
        state.launch_into_new_locus(PanelKey::new("agent.session", "new"));
        let chat_pid = state.focused_panel_id().unwrap();
        let chat_locus = state.active_locus;
        assert_ne!(chat_pid, inbox_pid);

        // 1) Clicking a panel link for a NOT-YET-OPEN panel opens it as a focused child beside chat!
        let opened = state.open_link_from_panel(
            Some(chat_pid),
            "superapp://panel/custom.panels".into(),
        );
        assert!(opened);
        let cp_list_pid = state.focused_panel_id().unwrap();
        assert_ne!(cp_list_pid, chat_pid);
        assert_eq!(
            state.panels[&cp_list_pid].key,
            PanelKey::new("custom.panels", "all")
        );
        assert_eq!(state.active_locus, chat_locus);

        // 2) Clicking a panel link for an ALREADY-OPEN panel (in Locus 0!) moves focus directly
        //    to the existing panel without opening a duplicate!
        state.focus_panel(chat_pid);
        let panel_count_before = state.panels.len();
        let focused = state.open_link_from_panel(
            Some(chat_pid),
            "superapp://panel/mail.inbox".into(),
        );
        assert!(focused);
        assert_eq!(state.focused_panel_id(), Some(inbox_pid));
        assert_eq!(
            state.panels.len(),
            panel_count_before,
            "clicking link to an already-open panel must move focus, never duplicate"
        );

        // 3) Untrusted MailThread panel MUST NOT be able to trigger internal panel links!
        state.launch_into_new_locus(PanelKey::new("mail.thread", "thr-101"));
        let mail_pid = state.focused_panel_id().unwrap();
        let ignored = state.open_link_from_panel(
            Some(mail_pid),
            "superapp://panel/mail.inbox".into(),
        );
        assert!(!ignored);
        assert_eq!(
            state.focused_panel_id(),
            Some(mail_pid),
            "mail thread links must never navigate internal superapp://panel links"
        );
    }

    #[test]
    fn launcher_search_over_5000_live_mail_threads_is_fast_and_accurate() {
        let mut state = ShellState::demo();
        state.store.mail_live_mode = true;
        state.store.mail.threads = (0..5_000)
            .map(|i| crate::mail_model::MailThreadRecord {
                id: format!("fm:user@example.com:t:T{i:05}"),
                account_id: "fm:user@example.com".into(),
                account_label: "Work".into(),
                remote_thread_id: format!("T{i:05}"),
                folder: crate::mail_model::MailFolder::Inbox,
                subject: if i == 4_321 {
                    "Quarterly Budget Approval".into()
                } else {
                    format!("Routine notification batch #{i} from service")
                },
                snippet: String::new(),
                from_name: if i == 4_321 {
                    "Elena Rostova".into()
                } else {
                    format!("Service Bot {i}")
                },
                from_email: format!("bot{i}@example.com"),
                last_message_at: 1_700_000_000_000 + i as i64,
                time_label: "12:00".into(),
                unread: false,
                starred: false,
                has_attachments: false,
                has_draft: false,
                message_count: 1,
                messages_loaded: false,
                messages: vec![],
            })
            .collect();

        // Exact/subsequence + typo matching across 5,000 live mail threads!
        let t0 = std::time::Instant::now();
        for q in [
            "inobx",
            "quarterly budget",
            "elena",
            "acocu",
            "custom",
            "zzzznotfound",
        ] {
            state.launcher_query = q.into();
            let res = state.launcher_results();
            match q {
                "inobx" => assert!(
                    res.iter().any(|r| r.template.key == PanelKey::new("mail.inbox", "primary")),
                    "typo query 'inobx' must still match Inbox"
                ),
                "quarterly budget" => assert_eq!(
                    res.first().map(|r| r.template.title.as_str()),
                    Some("Quarterly Budget Approval"),
                    "exact thread match must rank #1 across 5,000 threads"
                ),
                "elena" => assert!(
                    res.iter()
                        .any(|r| r.template.title == "Quarterly Budget Approval"),
                    "sender match must surface thread"
                ),
                "acocu" => assert!(
                    res.iter()
                        .any(|r| r.template.key == PanelKey::new("mail.accounts", "all")),
                    "prefix typo 'acocu' must still match Mail Accounts"
                ),
                _ => {}
            }
        }
        let elapsed = t0.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(800),
            "6 launcher queries over 5,000 live mail threads took {elapsed:?} (should be fast even in debug builds)"
        );
    }

    #[test]
    fn custom_panel_ai_approvals_inject_native_brick_alert_when_unfocused_and_hide_panel_chats() {
        use crate::agent_model::{
            AgentChatSummary, AgentHydration, AgentRunStatus, PanelApprovalItem,
        };
        use crate::custom_panel_model::{
            CustomPanelBrick, CustomPanelCapability, CustomPanelSnapshot, CustomPanelSummary,
            CustomPanelsHydration,
        };
        use crate::ui::Brick;

        let mut state = ShellState::demo();
        state.apply_custom_panels_hydration(CustomPanelsHydration {
            panels: vec![CustomPanelSummary {
                slug: "triage".into(),
                title: "Inbox Triage".into(),
                subtitle: String::new(),
                description: String::new(),
                kind_label: "Custom".into(),
                default_width: 6,
                launcher_visible: true,
                capabilities: vec![
                    CustomPanelCapability::SqlRead,
                    CustomPanelCapability::AiActions,
                ],
                version: 1,
                enabled: true,
                last_error: None,
                created_ms: 1,
                updated_ms: 1,
            }],
            details: vec![],
        });

        // Open custom panel in a new locus, hydrate its snapshot, then switch back to locus 0 so it is unfocused.
        state.launch_into_new_locus(PanelKey::new("custom.triage", ""));
        let cp_pid = state.focused_panel_id().unwrap();
        state.apply_custom_panel_snapshot(CustomPanelSnapshot {
            panel_id: cp_pid.0,
            slug: "triage".into(),
            arg: String::new(),
            generation: 1,
            version: 1,
            title: "Inbox Triage".into(),
            about: "Triage".into(),
            width_units: 6,
            bricks: vec![CustomPanelBrick::Header {
                title: "Inbox Triage".into(),
                stats: vec![],
            }],
            actions: vec![],
            sql_queries: vec![],
            error: None,
        });
        let locus0 = state.loci[0].id;
        state.switch_locus_by_id(locus0);
        assert_ne!(state.focused_panel_id(), Some(cp_pid));

        // Hydrate an awaiting-approval AI run originating from `custom.triage` + one normal user chat.
        state.apply_agent_hydration(AgentHydration {
            chats: vec![
                AgentChatSummary {
                    id: "chat-user".into(),
                    title: "Normal User Chat".into(),
                    model: "claude-opus-5-5".into(),
                    status: AgentRunStatus::Done,
                    last_preview: "Hi".into(),
                    updated_ms: 2,
                    updated_label: "now".into(),
                    turn_count: 1,
                    awaiting_approval: false,
                    last_error: None,
                    sync_excluded: false,
                    active_origin_label: None,
                    panel_origin_slug: None,
                    panel_origin_id: None,
                },
                AgentChatSummary {
                    id: "chat-panel".into(),
                    title: "Inbox Triage · AI".into(),
                    model: "claude-haiku-5-5".into(),
                    status: AgentRunStatus::WaitingApproval,
                    last_preview: "Drafting reply".into(),
                    updated_ms: 3,
                    updated_label: "now".into(),
                    turn_count: 1,
                    awaiting_approval: true,
                    last_error: None,
                    sync_excluded: true,
                    active_origin_label: None,
                    panel_origin_slug: Some("triage".into()),
                    panel_origin_id: Some(cp_pid.0),
                },
            ],
            chat_details: vec![],
            panel_approvals: vec![PanelApprovalItem {
                panel_id: cp_pid.0,
                panel_slug: "triage".into(),
                panel_title: "Inbox Triage".into(),
                transient: false,
                from_user_gesture: false,
                prompt_preview: "Triage new email".into(),
                chat_id: "chat-panel".into(),
                run_id: "run-1".into(),
                call_id: "call-1".into(),
                action_name: "mail.send_draft".into(),
                summary_label: "Send draft".into(),
                input_fields: vec![("To".into(), "a@b.com".into())],
                input_json: r#"{"draft_id":"d1"}"#.into(),
                allow_enabled: true,
            }],
            ..Default::default()
        });

        // 1. Unfocused custom panel approval surfaces a GlobalAlert banner with Review action!
        let alert_id = state
            .global_alerts
            .iter()
            .find(|a| a.message.contains("mail.send_draft"))
            .expect("expected unfocused panel approval GlobalAlert")
            .id;

        // 2. Triggering the alert jumps straight to the custom panel and clears the banner!
        state.trigger_global_alert(alert_id);
        assert_eq!(state.focused_panel_id(), Some(cp_pid));
        assert!(
            state
                .global_alerts
                .iter()
                .all(|a| !a.message.contains("mail.send_draft")),
            "alert must clear while its custom panel is focused"
        );

        // 2b. Moving focus away (or opening Overview) while the approval is still pending
        // immediately re-surfaces the GlobalAlert banner without waiting for a new hydration!
        state.toggle_overview();
        let overview_alert_id = state
            .global_alerts
            .iter()
            .find(|a| a.message.contains("mail.send_draft"))
            .expect("overview obscuring focused panel must re-surface GlobalAlert")
            .id;
        state.toggle_overview();
        assert!(
            state
                .global_alerts
                .iter()
                .all(|a| !a.message.contains("mail.send_draft")),
            "closing overview back to focused panel must clear GlobalAlert"
        );
        // Switching away to another locus surfaces it; dismissing it respects user dismissal!
        state.switch_locus_index(0);
        let away_alert_id = state
            .global_alerts
            .iter()
            .find(|a| a.message.contains("mail.send_draft"))
            .expect("switching away from focused panel must surface GlobalAlert")
            .id;
        assert_ne!(overview_alert_id, away_alert_id);
        state.dismiss_global_alert(away_alert_id);
        state.toggle_overview();
        state.toggle_overview();
        assert!(
            state
                .global_alerts
                .iter()
                .all(|a| !a.message.contains("mail.send_draft")),
            "explicitly dismissed approval alert must not re-pop on subsequent focus transitions"
        );
        state.focus_panel(cp_pid);

        // 3. The custom panel view injects Brick::PanelApprovals right after Header (index 1).
        let view = state.panel_view(cp_pid).unwrap();
        assert!(matches!(view.document.bricks.first(), Some(Brick::Header { .. })));
        let Some(Brick::PanelApprovals(cards)) = view.document.bricks.get(1) else {
            panic!("expected Brick::PanelApprovals injected at brick index 1");
        };
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].call_id, "call-1");
        assert!(cards[0].origin_label.contains("reactive / automatic"));

        // 4. Default agent.sessions hides panel-originated chat unless filtered with `@panel`.
        let (default_rows, _) = crate::apps::agents::sessions_list_source(&state.store, "");
        assert_eq!(default_rows.len(), 1);
        assert_eq!(default_rows[0].key, "chat:chat-user");
        let (panel_rows, _) = crate::apps::agents::sessions_list_source(&state.store, "@panel");
        assert_eq!(panel_rows.len(), 2);

        // 5. Resolving the approval optimistically removes the Brick::PanelApprovals card!
        state.resolve_agent_approval("chat-panel".into(), "run-1".into(), "call-1".into(), true);
        let view_after = state.panel_view(cp_pid).unwrap();
        assert!(!view_after
            .document
            .bricks
            .iter()
            .any(|b| matches!(b, Brick::PanelApprovals(_))));
    }
}
