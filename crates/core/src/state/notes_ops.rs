//! `ShellState` domain operations, live hydration, autosave scheduling, conflict recovery,
//! FTS5 search dispatch, Trash Undo alerts, and external sync/agent refresh for Notes.

use std::collections::{HashMap, HashSet};

use crate::apps::notes::{
    effective_notes_scope, optimistic_restore_notes, optimistic_update_note_body,
    plain_search_query,
};
use crate::apps::PanelState;
use crate::effects::Effect;
use crate::notes_model::{
    NoteRecord, NoteSaveStatus, NoteViewMode, NotesHydration, NotesScope, SourceStyleSpan,
    SYNC_SPAN_PARSE_MAX_BYTES, clamp_style_spans, compute_note_revision, derive_note_excerpt,
    derive_note_title, markdown_source_spans, normalize_note_body, validate_note_body,
};
use crate::panel::{PanelId, PanelKey};
use crate::ui::{NavTarget, Tone};

use super::{GlobalAlertAction, ShellState};

fn spans_for_body(body: &str, precomputed: Option<&[SourceStyleSpan]>) -> Vec<SourceStyleSpan> {
    if let Some(sp) = precomputed {
        return clamp_style_spans(body, sp);
    }
    if body.len() <= SYNC_SPAN_PARSE_MAX_BYTES {
        markdown_source_spans(body)
    } else {
        Vec::new()
    }
}

impl ShellState {
    /// Transitions the Notes store into live SQLite-backed mode immediately on runtime startup,
    /// discarding seeded demo notes and resetting any pre-existing demo editors so no
    /// pre-hydration demo-mode window can silently drop edits.
    pub fn enter_notes_live_mode(&mut self) {
        if self.store.notes_live_mode {
            return;
        }
        self.store.notes_live_mode = true;
        self.store.notes_hydrated = false;
        self.store.notes = NotesHydration::default();
        self.store.notes_committed_revs.clear();
        self.store.notes_save_seqs.clear();
        self.store.notes_search_results.clear();
        self.store.notes_search_desired.clear();
        for panel in self.panels.values_mut() {
            if let PanelState::NotesEditor {
                loaded,
                base_revision,
                dirty,
                save_status,
                conflict_remote,
                ..
            } = &mut panel.state
            {
                *loaded = false;
                *base_revision = None;
                *dirty = false;
                *conflict_remote = None;
                *save_status = NoteSaveStatus::Saved;
            }
        }
        self.reconcile_visible_panels_hydration();
        let list_pids: Vec<PanelId> = self
            .panels
            .iter()
            .filter_map(|(&pid, p)| {
                matches!(&p.state, PanelState::NotesList { list, .. } if !list.filter_text.trim().is_empty())
                    .then_some(pid)
            })
            .collect();
        for pid in list_pids {
            self.request_notes_search_if_needed(pid);
        }
    }

    /// Reconciles a freshly spawned `NotesEditor` panel against any already-open live peer
    /// `NotesEditor` for the same `note_id`, inheriting uncommitted edits, authoritative
    /// committed `base_revision`, and save sequence counters cleanly.
    pub(crate) fn sync_new_note_editor_from_peer(&mut self, new_panel_id: PanelId) {
        let Some(target_note_id) = self.panels.get(&new_panel_id).and_then(|p| match &p.state {
            PanelState::NotesEditor { note_id, .. } => Some(note_id.clone()),
            _ => None,
        }) else {
            return;
        };

        let peer_snapshot = self.panels.iter().find_map(|(&pid, p)| {
            if pid == new_panel_id {
                return None;
            }
            match &p.state {
                PanelState::NotesEditor {
                    note_id,
                    loaded: true,
                    base_revision,
                    undo,
                    dirty,
                    save_seq,
                    acked_seq,
                    save_status,
                    trashed,
                    permanently_deleted,
                    not_found_transient,
                    conflict_remote,
                    cached_spans,
                    ..
                } if note_id == &target_note_id => Some((
                    undo.current_text().to_string(),
                    base_revision.clone(),
                    *dirty,
                    *save_seq,
                    *acked_seq,
                    save_status.clone(),
                    *trashed,
                    *permanently_deleted,
                    *not_found_transient,
                    conflict_remote.clone(),
                    cached_spans.clone(),
                )),
                _ => None,
            }
        });

        let Some((
            peer_body,
            peer_base_rev,
            peer_dirty,
            peer_save_seq,
            peer_acked_seq,
            peer_status,
            peer_trashed,
            peer_deleted,
            peer_not_found,
            peer_conflict,
            peer_spans,
        )) = peer_snapshot
        else {
            return;
        };

        if let Some(p) = self.panels.get_mut(&new_panel_id)
            && let PanelState::NotesEditor {
                loaded,
                base_revision,
                undo,
                dirty,
                save_seq,
                acked_seq,
                save_status,
                trashed,
                permanently_deleted,
                not_found_transient,
                conflict_remote,
                cached_spans_text,
                cached_spans,
                ..
            } = &mut p.state
        {
            *loaded = true;
            *base_revision = peer_base_rev;
            undo.reset(peer_body.clone());
            *dirty = peer_dirty;
            *save_seq = peer_save_seq;
            *acked_seq = peer_acked_seq;
            *save_status = peer_status;
            *trashed = peer_trashed;
            *permanently_deleted = peer_deleted;
            *not_found_transient = peer_not_found;
            *conflict_remote = peer_conflict;
            *cached_spans = clamp_style_spans(&peer_body, &peer_spans);
            *cached_spans_text = peer_body;
        }
    }

    fn alloc_note_id(&mut self) -> (String, u64) {
        self.store.notes_next_seq = self.store.notes_next_seq.wrapping_add(1).max(1);
        let seq = self.store.notes_next_seq;
        let id = if self.store.notes_live_mode {
            uuid::Uuid::now_v7().to_string()
        } else {
            format!("note-local-{seq}")
        };
        (id, seq)
    }

    fn next_save_seq_for_note(&mut self, note_id: &str) -> u64 {
        let entry = self
            .store
            .notes_save_seqs
            .entry(note_id.to_string())
            .or_insert(0);
        *entry = entry.wrapping_add(1).max(1);
        *entry
    }

    /// Creates a brand-new note with an immediately permanent ID (UUIDv7 in live mode) and
    /// opens/focuses its `notes.editor` panel with 0ms latency.
    pub fn create_and_open_note_from(&mut self, from_panel: Option<PanelId>) -> PanelId {
        let is_live = self.store.notes_live_mode;
        let (note_id, seq) = self.alloc_note_id();
        let now_ms = self.logical_now_ms.max(seq) as i64;
        let rev = compute_note_revision(&note_id, "");
        let rec = NoteRecord {
            id: note_id.clone(),
            title: "Untitled".into(),
            body: String::new(),
            excerpt: String::new(),
            revision: rev.clone(),
            created_ms: now_ms,
            updated_ms: now_ms,
            trashed_ms: None,
            deleted_ms: None,
            time_label: "Just now".into(),
        };
        self.store.notes.active_notes.insert(0, rec.summary());
        self.store.notes.loaded_notes.insert(note_id.clone(), rec);
        self.store
            .notes_committed_revs
            .insert(note_id.clone(), rev);

        let target = NavTarget::new("notes.editor", &note_id, "Untitled");
        let opened_pid = if let Some(anchor) = from_panel {
            let open_parent = if matches!(
                self.panels.get(&anchor).map(|p| &p.state),
                Some(PanelState::NotesEditor { .. })
            ) {
                self.parent_panel_of(anchor)
                    .filter(|pid| {
                        matches!(
                            self.panels.get(pid).map(|p| &p.state),
                            Some(PanelState::NotesList { .. })
                        )
                    })
                    .unwrap_or(anchor)
            } else {
                anchor
            };
            self.open_child_from(open_parent, target, false);
            self.focused_panel_id().unwrap_or(open_parent)
        } else {
            self.launch_into_new_locus_id(PanelKey::new("notes.editor", &note_id))
        };

        for panel in self.panels.values_mut() {
            if let PanelState::NotesList { scope, list, .. } = &mut panel.state
                && effective_notes_scope(*scope, &list.filter_text) == NotesScope::Active
            {
                list.cursor_key = Some(note_id.clone());
            }
        }

        if is_live {
            let eid = self.effects.push(Effect::NotesCreate {
                note_id,
                body: String::new(),
            });
            self.store.notes_in_flight_mutations.insert(eid);
        }

        opened_pid
    }

    /// Creates a new note directly in a new Locus or the active Locus's Sidebar (called from `⌘K` Launcher).
    pub fn launch_new_note(&mut self, into_sidebar: bool, focus: bool) -> PanelId {
        let is_live = self.store.notes_live_mode;
        let (note_id, seq) = self.alloc_note_id();
        let now_ms = self.logical_now_ms.max(seq) as i64;
        let rev = compute_note_revision(&note_id, "");
        let rec = NoteRecord {
            id: note_id.clone(),
            title: "Untitled".into(),
            body: String::new(),
            excerpt: String::new(),
            revision: rev.clone(),
            created_ms: now_ms,
            updated_ms: now_ms,
            trashed_ms: None,
            deleted_ms: None,
            time_label: "Just now".into(),
        };
        self.store.notes.active_notes.insert(0, rec.summary());
        self.store.notes.loaded_notes.insert(note_id.clone(), rec);
        self.store
            .notes_committed_revs
            .insert(note_id.clone(), rev);

        let key = PanelKey::new("notes.editor", &note_id);
        let pid = if into_sidebar {
            self.launch_into_sidebar_id(key, focus)
        } else {
            self.launch_into_new_locus_id(key)
        };
        if is_live {
            let eid = self.effects.push(Effect::NotesCreate {
                note_id,
                body: String::new(),
            });
            self.store.notes_in_flight_mutations.insert(eid);
        }
        pid
    }

    /// Edits a `notes.editor` panel's text with full before/after caret metadata, burst-coalesced
    /// undo, 256 KiB + JSON-escaped validation, live CommonMark source spans (background-deferred
    /// over 32 KiB), shared per-note monotonic save sequence, peer-panel sync, and debounced autosave.
    #[allow(clippy::too_many_arguments)]
    pub fn edit_note_text_with_cursor_range(
        &mut self,
        panel_id: PanelId,
        raw_next: String,
        before_anchor: Option<usize>,
        before_head: Option<usize>,
        anchor: usize,
        head: usize,
        now_ms: u64,
        force_break: bool,
    ) -> bool {
        if now_ms > self.logical_now_ms {
            self.logical_now_ms = now_ms;
        }
        let eff_now_ms = if now_ms > 0 {
            now_ms
        } else {
            self.logical_now_ms = self.logical_now_ms.saturating_add(100);
            self.logical_now_ms
        };
        let normalized = normalize_note_body(&raw_next);
        let is_live = self.store.notes_live_mode;

        if let Err(err_msg) = validate_note_body(&normalized) {
            if let Some(p) = self.panels.get_mut(&panel_id)
                && let PanelState::NotesEditor { save_status, .. } = &mut p.state
            {
                *save_status = NoteSaveStatus::Error(err_msg);
            }
            return false;
        }

        let Some((nid, base_rev)) = self.panels.get(&panel_id).and_then(|p| match &p.state {
            PanelState::NotesEditor {
                note_id,
                loaded: true,
                trashed: false,
                permanently_deleted: false,
                not_found_transient: false,
                mode: NoteViewMode::Source,
                base_revision,
                ..
            } => Some((note_id.clone(), base_revision.clone())),
            _ => None,
        }) else {
            return false;
        };

        let seq = self.next_save_seq_for_note(&nid);

        let Some(p) = self.panels.get_mut(&panel_id) else {
            return false;
        };
        let PanelState::NotesEditor {
            undo,
            dirty,
            save_seq,
            acked_seq,
            save_status,
            conflict_remote,
            cached_spans_text,
            cached_spans,
            last_restored_cursor,
            ..
        } = &mut p.state
        else {
            return false;
        };

        *last_restored_cursor = None;
        let changed = undo.commit_edit_with_before_cursor(
            normalized.clone(),
            before_anchor,
            before_head,
            anchor,
            head,
            eff_now_ms,
            force_break,
        );
        if !changed {
            return false;
        }

        if normalized.len() <= SYNC_SPAN_PARSE_MAX_BYTES {
            *cached_spans = markdown_source_spans(&normalized);
            *cached_spans_text = normalized.clone();
        } else {
            *cached_spans = clamp_style_spans(&normalized, cached_spans);
            *cached_spans_text = normalized.clone();
        }

        *save_seq = seq;
        if !is_live {
            *acked_seq = seq;
        }
        *dirty = is_live;
        let has_conflict = conflict_remote.is_some();
        if !has_conflict {
            *save_status = if is_live {
                NoteSaveStatus::Saving
            } else {
                NoteSaveStatus::Saved
            };
        }

        self.mirror_edit_to_peer_note_panels(
            panel_id,
            &nid,
            &normalized,
            base_rev.as_deref(),
            seq,
            is_live,
        );

        optimistic_update_note_body(&mut self.store, &nid, &normalized, eff_now_ms as i64);

        if is_live {
            if has_conflict {
                // Keep the worker's retained conflict copy in sync with post-conflict typing so
                // Cmd+Q / close / Android onPause never drops subsequent keystrokes.
                self.effects.push_ephemeral(Effect::NotesUpdateConflict {
                    note_id: nid,
                    body: normalized,
                    seq,
                });
            } else {
                self.effects.push_ephemeral(Effect::NotesSaveBody {
                    note_id: nid,
                    body: normalized,
                    seq,
                    base_revision: base_rev,
                });
            }
        }
        true
    }

    /// Convenience wrapper when caller has only post-edit cursor offsets.
    pub fn edit_note_text_with_cursor(
        &mut self,
        panel_id: PanelId,
        raw_next: String,
        anchor: usize,
        head: usize,
        now_ms: u64,
        force_break: bool,
    ) -> bool {
        self.edit_note_text_with_cursor_range(
            panel_id,
            raw_next,
            None,
            None,
            anchor,
            head,
            now_ms,
            force_break,
        )
    }

    /// Mirrors an edit or undo/redo from `source_panel` to any other open `NotesEditor` panels
    /// displaying `note_id`, keeping buffers, `base_revision`, and `save_seq` coherent across peers.
    fn mirror_edit_to_peer_note_panels(
        &mut self,
        source_panel: PanelId,
        note_id: &str,
        next_body: &str,
        source_base_rev: Option<&str>,
        seq: u64,
        is_live: bool,
    ) {
        let has_peer = self.panels.iter().any(|(&pid, p)| {
            pid != source_panel
                && matches!(&p.state, PanelState::NotesEditor { note_id: nid, .. } if nid == note_id)
        });
        if !has_peer {
            return;
        }
        let spans = if next_body.len() <= SYNC_SPAN_PARSE_MAX_BYTES {
            Some(markdown_source_spans(next_body))
        } else {
            None
        };
        for (&pid, panel) in &mut self.panels {
            if pid == source_panel {
                continue;
            }
            if let PanelState::NotesEditor {
                note_id: pid_note,
                loaded,
                base_revision,
                undo,
                dirty,
                save_seq,
                acked_seq,
                save_status,
                not_found_transient,
                cached_spans_text,
                cached_spans,
                ..
            } = &mut panel.state
                && pid_note == note_id
            {
                let was_unloaded = !*loaded;
                *loaded = true;
                *not_found_transient = false;
                if source_base_rev.is_some() {
                    *base_revision = source_base_rev.map(str::to_string);
                }
                if was_unloaded {
                    undo.reset(next_body.to_string());
                } else {
                    undo.commit_external(next_body.to_string());
                }
                if let Some(ref s) = spans {
                    *cached_spans = s.clone();
                } else {
                    *cached_spans = clamp_style_spans(next_body, cached_spans);
                }
                *cached_spans_text = next_body.to_string();
                *save_seq = seq;
                if !is_live {
                    *acked_seq = seq;
                }
                *dirty = is_live;
                *save_status = if is_live {
                    NoteSaveStatus::Saving
                } else {
                    NoteSaveStatus::Saved
                };
            }
        }
    }

    /// Resolves an active CAS conflict on `panel_id`:
    /// - `keep_mine == true` ("Overwrite Remote"): rebases onto the live DB revision and saves immediately.
    /// - `keep_mine == false` ("Reload External"): pushes remote body via `commit_external` (so
    ///   `Cmd+Z` can still recover local edits), updates `base_revision`, and clears the conflict.
    pub fn resolve_note_conflict(&mut self, panel_id: PanelId, keep_mine: bool) -> bool {
        let Some((nid, local_body, live_rev, live_body)) =
            self.panels.get(&panel_id).and_then(|p| match &p.state {
                PanelState::NotesEditor {
                    note_id,
                    undo,
                    conflict_remote: Some((rev, body)),
                    ..
                } => Some((
                    note_id.clone(),
                    undo.current_text().to_string(),
                    rev.clone(),
                    body.clone(),
                )),
                _ => None,
            })
        else {
            return false;
        };

        let is_live = self.store.notes_live_mode;
        if keep_mine {
            let seq = self.next_save_seq_for_note(&nid);
            for panel in self.panels.values_mut() {
                if let PanelState::NotesEditor {
                    note_id,
                    base_revision,
                    dirty,
                    save_seq,
                    save_status,
                    conflict_remote,
                    ..
                } = &mut panel.state
                    && note_id == &nid
                {
                    *base_revision = Some(live_rev.clone());
                    *conflict_remote = None;
                    *save_seq = seq;
                    *dirty = is_live;
                    *save_status = if is_live {
                        NoteSaveStatus::Saving
                    } else {
                        NoteSaveStatus::Saved
                    };
                }
            }
            if is_live {
                self.effects.push_ephemeral(Effect::NotesSaveBody {
                    note_id: nid.clone(),
                    body: local_body,
                    seq,
                    base_revision: Some(live_rev),
                });
                self.effects.push_ephemeral(Effect::NotesFlush {
                    note_id: Some(nid),
                    on_close: false,
                });
            }
        } else {
            // Advance save_seq past any in-flight stale SaveFailed events so reloading remote
            // never re-raises a stale conflict banner!
            let seq = self.next_save_seq_for_note(&nid);
            let spans = spans_for_body(&live_body, None);
            for panel in self.panels.values_mut() {
                if let PanelState::NotesEditor {
                    note_id,
                    base_revision,
                    undo,
                    dirty,
                    save_seq,
                    acked_seq,
                    save_status,
                    conflict_remote,
                    cached_spans_text,
                    cached_spans,
                    ..
                } = &mut panel.state
                    && note_id == &nid
                {
                    if undo.current_text() != live_body {
                        undo.commit_external(live_body.clone());
                    }
                    *base_revision = Some(live_rev.clone());
                    *conflict_remote = None;
                    *dirty = false;
                    *save_seq = seq;
                    *acked_seq = seq;
                    *save_status = NoteSaveStatus::Saved;
                    *cached_spans = spans.clone();
                    *cached_spans_text = live_body.clone();
                }
            }
            if is_live {
                self.effects
                    .push_ephemeral(Effect::NotesDiscardConflict { note_id: nid.clone() });
            }
            self.store
                .notes_committed_revs
                .insert(nid.clone(), live_rev.clone());
            if let Some(s) = self
                .store
                .notes
                .active_notes
                .iter_mut()
                .chain(self.store.notes.trashed_notes.iter_mut())
                .find(|n| n.id == nid)
            {
                s.title = derive_note_title(&live_body);
                s.excerpt = derive_note_excerpt(&live_body);
                s.revision = live_rev;
                s.body_bytes = live_body.len();
            }
        }
        true
    }

    /// Commits a local Undo/Redo on a `NotesEditor` panel, recomputing spans & queuing autosave.
    pub(crate) fn commit_note_undo_or_redo(&mut self, panel_id: PanelId, is_redo: bool) -> bool {
        self.logical_now_ms = self.logical_now_ms.saturating_add(1);
        let now_ms = self.logical_now_ms;
        let is_live = self.store.notes_live_mode;

        let Some((nid, base_rev, has_conflict)) =
            self.panels.get(&panel_id).and_then(|p| match &p.state {
                PanelState::NotesEditor {
                    note_id,
                    loaded: true,
                    trashed: false,
                    permanently_deleted: false,
                    not_found_transient: false,
                    mode: NoteViewMode::Source,
                    base_revision,
                    conflict_remote,
                    ..
                } => Some((
                    note_id.clone(),
                    base_revision.clone(),
                    conflict_remote.is_some(),
                )),
                _ => None,
            })
        else {
            return false;
        };

        let snap = {
            let Some(p) = self.panels.get_mut(&panel_id) else {
                return false;
            };
            let PanelState::NotesEditor { undo, .. } = &mut p.state else {
                return false;
            };
            let res = if is_redo { undo.redo() } else { undo.undo() };
            match res.cloned() {
                Some(s) => s,
                None => return false,
            }
        };

        let seq = self.next_save_seq_for_note(&nid);

        if let Some(p) = self.panels.get_mut(&panel_id)
            && let PanelState::NotesEditor {
                dirty,
                save_seq,
                acked_seq,
                save_status,
                cached_spans_text,
                cached_spans,
                last_restored_cursor,
                restored_cursor_epoch,
                ..
            } = &mut p.state
        {
            *last_restored_cursor = Some((snap.anchor, snap.head));
            *restored_cursor_epoch = restored_cursor_epoch.wrapping_add(1);
            if snap.text.len() <= SYNC_SPAN_PARSE_MAX_BYTES {
                *cached_spans = markdown_source_spans(&snap.text);
            } else {
                *cached_spans = clamp_style_spans(&snap.text, cached_spans);
            }
            *cached_spans_text = snap.text.clone();
            *save_seq = seq;
            if !is_live {
                *acked_seq = seq;
            }
            *dirty = is_live;
            if !has_conflict {
                *save_status = if is_live {
                    NoteSaveStatus::Saving
                } else {
                    NoteSaveStatus::Saved
                };
            }
        }

        self.mirror_edit_to_peer_note_panels(
            panel_id,
            &nid,
            &snap.text,
            base_rev.as_deref(),
            seq,
            is_live,
        );
        optimistic_update_note_body(&mut self.store, &nid, &snap.text, now_ms as i64);

        if is_live {
            if has_conflict {
                self.effects.push_ephemeral(Effect::NotesUpdateConflict {
                    note_id: nid,
                    body: snap.text,
                    seq,
                });
            } else {
                self.effects.push_ephemeral(Effect::NotesSaveBody {
                    note_id: nid,
                    body: snap.text,
                    seq,
                    base_revision: base_rev,
                });
            }
        }
        true
    }

    /// Takes the restored `(anchor, head)` caret produced by the most recent Undo/Redo on `panel_id`.
    pub fn take_note_restored_cursor(&mut self, panel_id: PanelId) -> Option<(usize, usize)> {
        let p = self.panels.get_mut(&panel_id)?;
        if let PanelState::NotesEditor {
            last_restored_cursor,
            ..
        } = &mut p.state
        {
            return last_restored_cursor.take();
        }
        None
    }

    /// Confirms SQLite creation of a locally minted note ID without overwriting already-typed
    /// edits or repopulating `loaded_notes` for an already-closed editor.
    pub fn apply_notes_created(&mut self, note: NoteRecord) {
        self.store.notes_live_mode = true;
        let open_ids: HashSet<String> = self.open_note_ids().into_iter().collect();
        let has_ahead_editor = self.panels.values().any(|p| {
            matches!(
                &p.state,
                PanelState::NotesEditor {
                    note_id,
                    dirty,
                    save_seq,
                    ..
                } if note_id == &note.id && (*dirty || *save_seq > 0)
            )
        });
        let seq_already_issued = self.store.notes_save_seqs.get(&note.id).copied().unwrap_or(0) > 0;
        self.store
            .notes_committed_revs
            .entry(note.id.clone())
            .or_insert_with(|| note.revision.clone());

        if !has_ahead_editor && !seq_already_issued {
            self.store.notes.active_notes.retain(|n| n.id != note.id);
            self.store.notes.active_notes.insert(0, note.summary());
            if open_ids.contains(&note.id) {
                self.store
                    .notes
                    .loaded_notes
                    .insert(note.id.clone(), note.clone());
            } else {
                self.store.notes.loaded_notes.remove(&note.id);
            }
        } else if !open_ids.contains(&note.id) {
            self.store.notes.loaded_notes.remove(&note.id);
        }

        for panel in self.panels.values_mut() {
            if let PanelState::NotesEditor {
                note_id,
                loaded,
                base_revision,
                dirty,
                save_seq,
                acked_seq,
                save_status,
                ..
            } = &mut panel.state
                && note_id == &note.id
            {
                *loaded = true;
                if base_revision.is_none() {
                    *base_revision = Some(note.revision.clone());
                }
                if !*dirty && *save_seq <= *acked_seq {
                    *save_status = NoteSaveStatus::Saved;
                }
            }
        }
        self.refresh_open_notes_searches();
    }

    /// Applies full Notes hydration from `NotesEngine` without clobbering uncommitted local typing,
    /// while strictly evicting closed/stale `loaded_notes` entries so late hydrations can never
    /// repopulate a closed note with a stale body.
    pub fn apply_notes_hydration(&mut self, hyd: NotesHydration) {
        self.store.notes_live_mode = true;

        if !self.store.notes_in_flight_mutations.is_empty() {
            return;
        }
        self.store.notes_hydrated = true;

        let dirty_edits: HashMap<String, String> = self
            .panels
            .values()
            .filter_map(|p| match &p.state {
                PanelState::NotesEditor {
                    note_id,
                    loaded: true,
                    dirty,
                    save_seq,
                    acked_seq,
                    undo,
                    permanently_deleted,
                    ..
                } if !*permanently_deleted && (*dirty || *save_seq > *acked_seq) => {
                    Some((note_id.clone(), undo.current_text().to_string()))
                }
                _ => None,
            })
            .collect();

        let open_ids: HashSet<String> = self.open_note_ids().into_iter().collect();

        // Update authoritative committed revisions from SQLite summaries.
        for s in hyd.active_notes.iter().chain(hyd.trashed_notes.iter()) {
            self.store
                .notes_committed_revs
                .insert(s.id.clone(), s.revision.clone());
        }

        let mut next_active = hyd.active_notes;
        for (nid, body) in &dirty_edits {
            if let Some(s) = next_active.iter_mut().find(|n| n.id == *nid) {
                s.title = derive_note_title(body);
                s.excerpt = derive_note_excerpt(body);
                s.body_bytes = body.len();
            }
        }
        self.store.notes.active_notes = next_active;
        self.store.notes.trashed_notes = hyd.trashed_notes;

        let summary_state: HashMap<String, (String, Option<i64>)> = self
            .store
            .notes
            .active_notes
            .iter()
            .chain(self.store.notes.trashed_notes.iter())
            .map(|s| (s.id.clone(), (s.revision.clone(), s.trashed_ms)))
            .collect();

        self.store.notes.loaded_notes.retain(|id, cached| {
            if !open_ids.contains(id) {
                return false;
            }
            if dirty_edits.contains_key(id) {
                return true;
            }
            match summary_state.get(id) {
                Some((rev, t_ms)) => {
                    cached.revision == *rev
                        && cached.trashed_ms == *t_ms
                        && compute_note_revision(id, &cached.body) == *rev
                }
                None => false,
            }
        });

        // Only cache bodies for CURRENTLY OPEN clean notes (never let late hydration re-insert
        // a stale body for an already-closed note!).
        for (id, rec) in hyd.loaded_notes {
            if open_ids.contains(&id)
                && !dirty_edits.contains_key(&id)
                && compute_note_revision(&id, &rec.body) == rec.revision
            {
                self.store.notes.loaded_notes.insert(id, rec);
            }
        }

        for panel in self.panels.values_mut() {
            match &mut panel.state {
                PanelState::NotesEditor {
                    note_id,
                    trashed,
                    permanently_deleted,
                    confirm_perm_delete_rev,
                    ..
                } if !*permanently_deleted => {
                    let in_trash = self
                        .store
                        .notes
                        .trashed_notes
                        .iter()
                        .any(|n| n.id == *note_id);
                    let in_active = self
                        .store
                        .notes
                        .active_notes
                        .iter()
                        .any(|n| n.id == *note_id);
                    if in_trash {
                        *trashed = true;
                    } else if in_active {
                        *trashed = false;
                        *confirm_perm_delete_rev = None;
                    }
                }
                PanelState::NotesList {
                    confirm_perm_delete_keys,
                    confirm_empty_trash_keys,
                    ..
                } => {
                    confirm_perm_delete_keys
                        .retain(|k| self.store.notes.trashed_notes.iter().any(|n| &n.id == k));
                    if confirm_empty_trash_keys.len() != self.store.notes.trashed_notes.len() {
                        confirm_empty_trash_keys.clear();
                    }
                }
                _ => {}
            }
        }

        self.refresh_open_notes_searches();
    }

    /// Applies lazy `Effect::NotesLoad` result for an opened/previewed `NotesEditor`.
    pub fn apply_notes_loaded(
        &mut self,
        note_id: &str,
        note: Option<NoteRecord>,
        permanently_deleted: bool,
        load_error: Option<String>,
        precomputed_spans: Option<Vec<SourceStyleSpan>>,
    ) {
        let open_ids: HashSet<String> = self.open_note_ids().into_iter().collect();
        if let Some(ref rec) = note {
            self.store
                .notes_committed_revs
                .insert(note_id.to_string(), rec.revision.clone());
            if open_ids.contains(note_id) {
                self.store
                    .notes
                    .loaded_notes
                    .insert(note_id.to_string(), rec.clone());
            } else {
                self.store.notes.loaded_notes.remove(note_id);
            }
        } else if permanently_deleted {
            self.store.notes.loaded_notes.remove(note_id);
            self.store.notes_committed_revs.remove(note_id);
        }

        let computed_spans = note
            .as_ref()
            .map(|rec| spans_for_body(&rec.body, precomputed_spans.as_deref()));

        for panel in self.panels.values_mut() {
            if let PanelState::NotesEditor {
                note_id: pid_note,
                loaded,
                base_revision,
                undo,
                dirty,
                save_seq,
                acked_seq,
                save_status,
                trashed,
                permanently_deleted: panel_deleted,
                not_found_transient,
                conflict_remote,
                confirm_perm_delete_rev,
                cached_spans_text,
                cached_spans,
                ..
            } = &mut panel.state
                && pid_note == note_id
            {
                if permanently_deleted {
                    *loaded = true;
                    *panel_deleted = true;
                    *not_found_transient = false;
                    *conflict_remote = None;
                    *dirty = false;
                    *confirm_perm_delete_rev = None;
                    *save_status = NoteSaveStatus::Saved;
                    continue;
                }
                if let Some(ref rec) = note {
                    let was_unloaded = !*loaded;
                    *loaded = true;
                    *panel_deleted = false;
                    *not_found_transient = false;
                    *trashed = rec.is_trashed();
                    if was_unloaded || (!*dirty && *save_seq <= *acked_seq) {
                        *base_revision = Some(rec.revision.clone());
                        *conflict_remote = None;
                        *save_status = NoteSaveStatus::Saved;
                        if was_unloaded || undo.current_text() != rec.body {
                            if was_unloaded || (undo.current_text().is_empty() && !undo.can_undo())
                            {
                                undo.reset(rec.body.clone());
                            } else {
                                undo.commit_external(rec.body.clone());
                            }
                            if let Some(ref sp) = computed_spans {
                                *cached_spans = sp.clone();
                            }
                            *cached_spans_text = rec.body.clone();
                        }
                    }
                } else if let Some(ref err) = load_error {
                    // Transient SQLite load failure: keep unloaded (read-only) with clear error
                    // instead of falsely marking the note as permanently deleted.
                    *loaded = false;
                    *panel_deleted = false;
                    *save_status = NoteSaveStatus::Error(format!("Failed to load note: {err}"));
                } else {
                    // Missing row (not tombstoned — e.g. link to a note still syncing in):
                    // lock read-only cleanly without permanently branding it "Deleted Note".
                    *loaded = true;
                    *panel_deleted = false;
                    *not_found_transient = true;
                    *dirty = false;
                    *save_status = NoteSaveStatus::Saved;
                }
            }
        }
    }

    /// Acknowledges a completed debounced autosave from `NotesEngine`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_notes_saved(
        &mut self,
        note_id: &str,
        seq: u64,
        title: String,
        excerpt: String,
        revision: String,
        updated_ms: i64,
        time_label: String,
        precomputed_spans: Option<Vec<SourceStyleSpan>>,
    ) {
        self.store
            .notes_committed_revs
            .insert(note_id.to_string(), revision.clone());

        if let Some(s) = self
            .store
            .notes
            .active_notes
            .iter_mut()
            .chain(self.store.notes.trashed_notes.iter_mut())
            .find(|n| n.id == note_id)
        {
            s.title = title.clone();
            s.excerpt = excerpt.clone();
            s.revision = revision.clone();
            s.updated_ms = updated_ms;
            s.time_label = time_label.clone();
        }
        self.store
            .notes
            .active_notes
            .sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| b.id.cmp(&a.id)));
        self.store
            .notes
            .trashed_notes
            .sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| b.id.cmp(&a.id)));

        let open_ids: HashSet<String> = self.open_note_ids().into_iter().collect();
        let mut matched_open_body: Option<String> = None;

        for panel in self.panels.values_mut() {
            if let PanelState::NotesEditor {
                note_id: pid_note,
                base_revision,
                undo,
                dirty,
                save_seq,
                acked_seq,
                save_status,
                conflict_remote,
                cached_spans_text,
                cached_spans,
                ..
            } = &mut panel.state
                && pid_note == note_id
            {
                if seq > *acked_seq {
                    *acked_seq = seq;
                    *base_revision = Some(revision.clone());
                    *conflict_remote = None;
                }
                if *acked_seq >= *save_seq {
                    *dirty = false;
                    *save_status = NoteSaveStatus::Saved;
                    let txt = undo.current_text();
                    if compute_note_revision(note_id, txt) == revision {
                        matched_open_body = Some(txt.to_string());
                    }
                    if let Some(ref sp) = precomputed_spans {
                        *cached_spans = clamp_style_spans(txt, sp);
                        *cached_spans_text = txt.to_string();
                    }
                }
            }
        }

        // Maintain strict cache coherence: never stamp a new `revision` onto a mismatched body in
        // `loaded_notes`, and evict closed notes so reopen always reloads fresh SQLite state!
        if !open_ids.contains(note_id) {
            self.store.notes.loaded_notes.remove(note_id);
        } else if let Some(body) = matched_open_body {
            if let Some(rec) = self.store.notes.loaded_notes.get_mut(note_id) {
                rec.title = title;
                rec.excerpt = excerpt;
                rec.body = body;
                rec.revision = revision;
                rec.updated_ms = updated_ms;
                rec.time_label = time_label;
            }
        } else if let Some(rec) = self.store.notes.loaded_notes.get(note_id)
            && compute_note_revision(note_id, &rec.body) != revision
        {
            self.store.notes.loaded_notes.remove(note_id);
        }

        self.refresh_open_notes_searches();
    }

    /// Surfaces an autosave failure inline on the editor without losing the user's text.
    /// On CAS conflicts (`conflict_remote = Some((live_rev, live_body))`), arms explicit recovery
    /// actions (`Overwrite Remote` / `Reload External`) and preserves a conflict copy on close/quit.
    pub fn apply_notes_save_failed(
        &mut self,
        note_id: &str,
        seq: u64,
        error: String,
        conflict_remote: Option<(String, String)>,
    ) {
        if let Some((ref live_rev, _)) = conflict_remote {
            self.store
                .notes_committed_revs
                .insert(note_id.to_string(), live_rev.clone());
        }
        for panel in self.panels.values_mut() {
            if let PanelState::NotesEditor {
                note_id: pid_note,
                save_seq,
                save_status,
                conflict_remote: panel_conflict,
                ..
            } = &mut panel.state
                && pid_note == note_id
                && seq >= *save_seq
            {
                if let Some(ref cr) = conflict_remote {
                    *panel_conflict = Some(cr.clone());
                    *save_status = NoteSaveStatus::Error(
                        "Updated externally while typing — choose Overwrite Remote or Reload External (closing saves a conflict copy).".into(),
                    );
                } else {
                    *save_status = NoteSaveStatus::Error(error.clone());
                }
            }
        }
    }

    /// Handles external updates from remote Sync apply or Agent `notes.*` tools.
    pub fn apply_external_note_updated(
        &mut self,
        note_id: &str,
        note: Option<NoteRecord>,
        permanently_deleted: bool,
        precomputed_spans: Option<Vec<SourceStyleSpan>>,
    ) {
        let open_ids: HashSet<String> = self.open_note_ids().into_iter().collect();
        if permanently_deleted {
            self.store.notes.loaded_notes.remove(note_id);
            self.store.notes_committed_revs.remove(note_id);
            self.store.notes.active_notes.retain(|n| n.id != note_id);
            self.store.notes.trashed_notes.retain(|n| n.id != note_id);
        } else if let Some(ref rec) = note {
            self.store
                .notes_committed_revs
                .insert(note_id.to_string(), rec.revision.clone());
            if open_ids.contains(note_id) {
                self.store
                    .notes
                    .loaded_notes
                    .insert(note_id.to_string(), rec.clone());
            } else {
                self.store.notes.loaded_notes.remove(note_id);
            }
        }

        let computed_spans = note
            .as_ref()
            .map(|rec| spans_for_body(&rec.body, precomputed_spans.as_deref()));

        for panel in self.panels.values_mut() {
            if let PanelState::NotesEditor {
                note_id: pid_note,
                loaded,
                base_revision,
                undo,
                dirty,
                save_seq,
                acked_seq,
                save_status,
                trashed,
                permanently_deleted: panel_deleted,
                not_found_transient,
                conflict_remote,
                confirm_perm_delete_rev,
                cached_spans_text,
                cached_spans,
                ..
            } = &mut panel.state
                && pid_note == note_id
            {
                if permanently_deleted {
                    *loaded = true;
                    *panel_deleted = true;
                    *not_found_transient = false;
                    *conflict_remote = None;
                    *dirty = false;
                    *confirm_perm_delete_rev = None;
                    *save_status = NoteSaveStatus::Saved;
                    continue;
                }
                if let Some(ref rec) = note {
                    let was_unloaded = !*loaded;
                    *loaded = true;
                    *panel_deleted = false;
                    *not_found_transient = false;
                    *trashed = rec.is_trashed();
                    *confirm_perm_delete_rev = None;
                    if was_unloaded || (!*dirty && *save_seq <= *acked_seq) {
                        *base_revision = Some(rec.revision.clone());
                        *conflict_remote = None;
                        *save_status = NoteSaveStatus::Saved;
                        if was_unloaded || undo.current_text() != rec.body {
                            if was_unloaded || (undo.current_text().is_empty() && !undo.can_undo())
                            {
                                undo.reset(rec.body.clone());
                            } else {
                                undo.commit_external(rec.body.clone());
                            }
                            if let Some(ref sp) = computed_spans {
                                *cached_spans = sp.clone();
                            }
                            *cached_spans_text = rec.body.clone();
                        }
                    } else if base_revision.as_deref() != Some(rec.revision.as_str())
                        && undo.current_text() != rec.body
                    {
                        // Genuine external body edit while user has dirty edits -> record conflict
                        // recovery state without overwriting the user's buffer.
                        *conflict_remote = Some((rec.revision.clone(), rec.body.clone()));
                        *save_status = NoteSaveStatus::Error(
                            "Updated externally while typing — choose Overwrite Remote or Reload External (closing saves a conflict copy).".into(),
                        );
                    } else if undo.current_text() == rec.body {
                        *base_revision = Some(rec.revision.clone());
                        *conflict_remote = None;
                    }
                }
            }
        }
        self.refresh_open_notes_searches();
    }

    /// Stores async FTS5 search results if the response still matches the panel's latest query.
    pub fn apply_notes_search_results(
        &mut self,
        scope: NotesScope,
        query: String,
        request_id: u64,
        matching_ids: Vec<String>,
    ) {
        let matching_panels: Vec<u64> = self
            .store
            .notes_search_desired
            .iter()
            .filter_map(|(&pid, (want_scope, want_q, want_req))| {
                (*want_scope == scope && *want_q == query && *want_req == request_id)
                    .then_some(pid)
            })
            .collect();
        for pid in matching_panels {
            self.store
                .notes_search_results
                .insert(pid, (scope, query.clone(), matching_ids.clone()));
        }
    }

    /// Re-runs active FTS5 queries on all open `notes.list` panels after local or remote data changes.
    pub(crate) fn refresh_open_notes_searches(&mut self) {
        if !self.store.notes_live_mode {
            return;
        }
        let list_pids: Vec<PanelId> = self
            .panels
            .iter()
            .filter_map(|(&pid, p)| match &p.state {
                PanelState::NotesList { list, .. }
                    if !plain_search_query(&list.filter_text).is_empty() =>
                {
                    Some(pid)
                }
                _ => None,
            })
            .collect();
        for pid in list_pids {
            self.store.notes_search_desired.remove(&pid.0);
            self.request_notes_search_if_needed(pid);
        }
    }

    /// Triggers an async FTS5 search when a `notes.list` panel's filter changes in live mode.
    pub(crate) fn request_notes_search_if_needed(&mut self, panel_id: PanelId) {
        if !self.store.notes_live_mode {
            return;
        }
        let Some((scope, plain_q)) = self.panels.get(&panel_id).and_then(|p| match &p.state {
            PanelState::NotesList { scope, list, .. } => {
                let eff = effective_notes_scope(*scope, &list.filter_text);
                Some((eff, plain_search_query(&list.filter_text)))
            }
            _ => None,
        }) else {
            return;
        };

        if plain_q.is_empty() {
            self.store.notes_search_results.remove(&panel_id.0);
            self.store.notes_search_desired.remove(&panel_id.0);
            return;
        }

        if self
            .store
            .notes_search_desired
            .get(&panel_id.0)
            .is_some_and(|(s, q, _)| *s == scope && *q == plain_q)
        {
            return;
        }

        self.store.notes_next_seq = self.store.notes_next_seq.wrapping_add(1).max(1);
        let request_id = self.store.notes_next_seq;
        self.store
            .notes_search_desired
            .insert(panel_id.0, (scope, plain_q.clone(), request_id));
        self.effects.push_ephemeral(Effect::NotesSearch {
            scope,
            query: plain_q,
            request_id,
        });
    }

    /// Requests full note body from `NotesEngine` if `note_id` is opened/previewed and not loaded yet.
    pub(crate) fn request_note_load_if_needed(&mut self, note_id: &str) {
        if !self.store.notes_live_mode {
            return;
        }
        let has_loaded_peer = self.panels.values().any(|p| {
            matches!(
                &p.state,
                PanelState::NotesEditor {
                    note_id: nid,
                    loaded: true,
                    ..
                } if nid == note_id
            )
        });
        if !has_loaded_peer && !self.store.notes.loaded_notes.contains_key(note_id) {
            self.effects.push_ephemeral(Effect::NotesLoad {
                note_id: note_id.to_string(),
            });
        }
    }

    /// Flushes a live `notes.editor` panel's pending debounced edit without clearing any list search
    /// state (used for Panel Context copy / inspect).
    pub(crate) fn flush_panel_note_only(&mut self, panel_id: PanelId) {
        if !self.store.notes_live_mode {
            return;
        }
        let flush_id = self.panels.get(&panel_id).and_then(|p| match &p.state {
            PanelState::NotesEditor {
                note_id,
                dirty,
                save_seq,
                acked_seq,
                permanently_deleted,
                conflict_remote,
                ..
            } if !*permanently_deleted
                && conflict_remote.is_none()
                && (*dirty || *save_seq > *acked_seq) =>
            {
                Some(note_id.clone())
            }
            _ => None,
        });
        if let Some(nid) = flush_id {
            self.effects.push_ephemeral(Effect::NotesFlush {
                note_id: Some(nid),
                on_close: false,
            });
        }
    }

    /// Flushes a closing `notes.editor` panel's pending debounced edit, signals close-rescue to
    /// `NotesEngine` so both known conflicts AND close-before-conflict races persist a conflict
    /// copy durably without duplication, cleans up search entries, and evicts `loaded_notes`.
    pub(crate) fn flush_closing_panel_note(&mut self, panel_id: PanelId) {
        self.store.notes_search_results.remove(&panel_id.0);
        self.store.notes_search_desired.remove(&panel_id.0);
        if !self.store.notes_live_mode {
            return;
        }

        let closing_info = self.panels.get(&panel_id).and_then(|p| match &p.state {
            PanelState::NotesEditor {
                note_id,
                dirty,
                save_seq,
                acked_seq,
                permanently_deleted,
                conflict_remote,
                ..
            } => Some((
                note_id.clone(),
                !*permanently_deleted && (*dirty || *save_seq > *acked_seq || conflict_remote.is_some()),
            )),
            _ => None,
        });

        let Some((nid, needs_flush_or_rescue)) = closing_info else {
            return;
        };

        let still_open_elsewhere = self.panels.iter().any(|(&pid, p)| {
            pid != panel_id
                && matches!(&p.state, PanelState::NotesEditor { note_id, .. } if note_id == &nid)
        });

        if needs_flush_or_rescue {
            self.effects.push_ephemeral(Effect::NotesFlush {
                note_id: Some(nid.clone()),
                on_close: !still_open_elsewhere,
            });
        }
        if !still_open_elsewhere {
            self.store.notes.loaded_notes.remove(&nid);
        }
    }

    /// Clears armed 2-step delete confirmations on a `NotesList` panel (called on cursor/mark/filter changes).
    pub(crate) fn clear_notes_list_delete_confirms(&mut self, panel_id: PanelId) {
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let PanelState::NotesList {
                confirm_perm_delete_keys,
                confirm_empty_trash_keys,
                ..
            } = &mut p.state
        {
            confirm_perm_delete_keys.clear();
            confirm_empty_trash_keys.clear();
        }
    }

    /// Pushes the temporary 10-second Bottom Bar Undo alert after trashing note(s).
    pub fn push_notes_trash_undo_alert(&mut self, note_ids: Vec<String>) {
        if note_ids.is_empty() {
            return;
        }
        self.global_alerts
            .retain(|a| !matches!(a.action, GlobalAlertAction::RestoreTrashedNotes { .. }));
        let msg = if note_ids.len() == 1 {
            "Moved 1 note to Trash".to_string()
        } else {
            format!("Moved {} notes to Trash", note_ids.len())
        };
        self.push_global_alert(
            msg,
            Tone::Neutral,
            "Undo",
            GlobalAlertAction::RestoreTrashedNotes { note_ids },
            None,
        );
    }

    /// Dismisses the Trash Undo alert after the 10-second window expires.
    pub fn apply_notes_trash_undo_expired(&mut self, note_ids: &[String]) {
        self.global_alerts.retain(|a| {
            !matches!(
                &a.action,
                GlobalAlertAction::RestoreTrashedNotes { note_ids: cur } if cur == note_ids
            )
        });
    }

    /// Executes the Bottom Bar `[Undo]` Trash alert cleanly (works in both demo & live mode).
    pub(crate) fn restore_trashed_notes_from_alert(&mut self, note_ids: Vec<String>) {
        if note_ids.is_empty() {
            return;
        }
        optimistic_restore_notes(&mut self.store, &note_ids);
        for panel in self.panels.values_mut() {
            if let PanelState::NotesEditor {
                note_id,
                trashed,
                confirm_perm_delete_rev,
                ..
            } = &mut panel.state
                && note_ids.iter().any(|id| id == note_id)
            {
                *trashed = false;
                *confirm_perm_delete_rev = None;
            }
        }
        if self.store.notes_live_mode {
            let eid = self.effects.push(Effect::NotesRestore { note_ids });
            self.store.notes_in_flight_mutations.insert(eid);
        }
    }

    /// Closes any open `notes.editor` panels showing any ID in `note_ids` (other than `except`).
    pub(crate) fn close_open_note_editors(&mut self, note_ids: &[String], except: Option<PanelId>) {
        if note_ids.is_empty() {
            return;
        }
        let to_close: Vec<PanelId> = self
            .panels
            .iter()
            .filter_map(|(&pid, p)| {
                if Some(pid) == except {
                    return None;
                }
                match &p.state {
                    PanelState::NotesEditor { note_id, .. }
                        if note_ids.iter().any(|id| id == note_id) =>
                    {
                        Some(pid)
                    }
                    _ => None,
                }
            })
            .collect();
        for pid in to_close {
            self.close_panel_preserving_terminals(pid);
        }
    }

    /// Returns all note IDs currently open or previewed across all Loci.
    pub fn open_note_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for panel in self.panels.values() {
            if let PanelState::NotesEditor { note_id, .. } = &panel.state
                && !ids.iter().any(|x| x == note_id)
            {
                ids.push(note_id.clone());
            }
        }
        ids
    }

    /// Records the completion/failure of a Notes effect from `NotesEngine`.
    pub fn apply_notes_effect_outcome(&mut self, effect_id: u64, ok: bool, detail: String) {
        if effect_id == 0 {
            return;
        }
        self.store.notes_in_flight_mutations.remove(&effect_id);
        if ok {
            self.effects.mark_applied(effect_id);
        } else {
            self.effects.mark_failed(effect_id, detail.clone());
            self.push_global_alert(
                format!("Notes: {detail}"),
                Tone::Alert,
                "Effects",
                GlobalAlertAction::OpenEffects {
                    focus_effect_id: Some(effect_id),
                },
                Some(effect_id),
            );
        }
    }
}
