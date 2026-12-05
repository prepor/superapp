//! Notes domain panels (`notes.list`, `notes.editor`) built from Superapp v2's
//! semantic Universal UI bricks (`Header`, `ListView`, `Editor`, `RichDocument`, `Text`).

use std::collections::HashMap;

use crate::effects::Effect;
use crate::listview::{FilterTagDef, ListRow, ListState, TagKind};
use crate::markdown::parse_markdown_to_rich_doc;
use crate::notes_model::{
    DocumentUndoStack, EditorPresentation, EditorSyntax, MAX_NOTE_BYTES, NOTE_SIZE_WARN_BYTES,
    NoteRecord, NoteSaveStatus, NoteSummary, NoteViewMode, NotesScope, SourceStyleSpan,
    compute_note_revision, derive_note_excerpt, derive_note_title, markdown_source_spans,
};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{Brick, InlineStat, NavTarget, TextKind, TextRunBlock, Tone, UiDocument};

use super::store::DemoStore;
use super::{ActionOutcome, PanelInstance, PanelState, sql_escape};

/// Resolves effective list scope (`Active` vs `Trash`) taking inline `@in:trash` / `@in:active` into account.
pub(crate) fn effective_notes_scope(base_scope: NotesScope, filter_text: &str) -> NotesScope {
    let mut resolved = base_scope;
    for tok in filter_text.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if let Some(val) = lower.strip_prefix("@in:") {
            let v = val.trim_matches('"');
            if v == "trash" {
                resolved = NotesScope::Trash;
            } else if v == "active" {
                resolved = NotesScope::Active;
            }
        }
    }
    resolved
}

/// Extracts plain-text search query (excluding `@tag` tokens) from a `notes.list` filter string.
pub(crate) fn plain_search_query(filter_text: &str) -> String {
    filter_text
        .split_whitespace()
        .filter(|tok| !tok.starts_with('@'))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn from_key(key: &PanelKey, store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "notes.list" => {
            let scope = NotesScope::from_arg(&key.arg);
            let list = ListState::new("notes.list", "Filter notes · @in:active @in:trash");
            (
                PanelWidth::new(4),
                PanelState::NotesList {
                    scope,
                    list,
                    confirm_perm_delete_keys: Vec::new(),
                    confirm_empty_trash_keys: Vec::new(),
                },
            )
        }
        "notes.editor" => {
            let note_id = key.arg.clone();
            let loaded_rec = store.notes.loaded_notes.get(&note_id);
            let loaded = loaded_rec.is_some() || !store.notes_live_mode;
            let body = loaded_rec.map(|n| n.body.clone()).unwrap_or_default();
            let base_revision = store
                .notes_committed_revs
                .get(&note_id)
                .cloned()
                .or_else(|| loaded_rec.map(|n| n.revision.clone()));
            let trashed = loaded_rec
                .map(NoteRecord::is_trashed)
                .unwrap_or_else(|| store.notes.trashed_notes.iter().any(|s| s.id == note_id));
            let permanently_deleted = loaded_rec.is_some_and(NoteRecord::is_deleted);
            let spans = if body.len() <= crate::notes_model::SYNC_SPAN_PARSE_MAX_BYTES {
                markdown_source_spans(&body)
            } else {
                Vec::new()
            };
            let cached_spans_text = body.clone();
            (
                PanelWidth::new(6),
                PanelState::NotesEditor {
                    note_id,
                    loaded,
                    base_revision,
                    mode: NoteViewMode::Source,
                    undo: DocumentUndoStack::new(body),
                    dirty: false,
                    save_seq: 0,
                    acked_seq: 0,
                    save_status: NoteSaveStatus::Saved,
                    trashed,
                    permanently_deleted,
                    not_found_transient: false,
                    conflict_remote: None,
                    confirm_perm_delete_rev: None,
                    cached_spans_text,
                    cached_spans: spans,
                    last_restored_cursor: None,
                    restored_cursor_epoch: 0,
                },
            )
        }
        _ => (
            PanelWidth::new(4),
            PanelState::NotesList {
                scope: NotesScope::Active,
                list: ListState::new("notes.list", "Filter notes · @in:active @in:trash"),
                confirm_perm_delete_keys: Vec::new(),
                confirm_empty_trash_keys: Vec::new(),
            },
        ),
    }
}

pub(super) fn panel_title(state: &PanelState, store: &DemoStore) -> String {
    match state {
        PanelState::NotesList { scope, list, .. } => {
            effective_notes_scope(*scope, &list.filter_text)
                .title()
                .to_string()
        }
        PanelState::NotesEditor {
            note_id,
            undo,
            permanently_deleted,
            ..
        } => {
            if *permanently_deleted {
                return "Deleted Note".into();
            }
            let text = undo.current_text();
            if !text.trim().is_empty() {
                return derive_note_title(text);
            }
            if let Some(s) = find_summary(store, note_id) {
                return s.title.clone();
            }
            "Untitled".into()
        }
        _ => "Notes".into(),
    }
}

fn find_summary<'a>(store: &'a DemoStore, note_id: &str) -> Option<&'a NoteSummary> {
    store
        .notes
        .active_notes
        .iter()
        .chain(store.notes.trashed_notes.iter())
        .find(|n| n.id == note_id)
}

pub(super) fn list_source(
    panel_id: u64,
    base_scope: NotesScope,
    filter_text: &str,
    store: &DemoStore,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let scope = effective_notes_scope(base_scope, filter_text);
    let plain_q = plain_search_query(filter_text);

    let all_in_scope: &[NoteSummary] = match scope {
        NotesScope::Active => &store.notes.active_notes,
        NotesScope::Trash => &store.notes.trashed_notes,
    };

    // If live FTS5 search results are available for this exact (scope, plain_q), filter summaries
    // to the FTS5 result set while preserving SQL order.
    let fts_match_ids: Option<&[String]> = if !plain_q.is_empty()
        && let Some((res_scope, res_q, ids)) = store.notes_search_results.get(&panel_id)
        && *res_scope == scope
        && *res_q == plain_q
    {
        Some(ids.as_slice())
    } else {
        None
    };

    let mut rows = Vec::with_capacity(all_in_scope.len());
    if let Some(ids) = fts_match_ids {
        let by_id: HashMap<&str, &NoteSummary> = all_in_scope
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();
        for id in ids {
            if let Some(&n) = by_id.get(id.as_str()) {
                rows.push(note_summary_to_row(n, scope, store, true));
            }
        }
    } else {
        for n in all_in_scope {
            rows.push(note_summary_to_row(n, scope, store, false));
        }
    }

    let tags = vec![FilterTagDef {
        name: "in".into(),
        kind: TagKind::Valued {
            suggestions: vec!["active".into(), "trash".into()],
        },
        description: "Notes scope (active or trash)".into(),
    }];

    (rows, tags)
}

fn note_summary_to_row(
    n: &NoteSummary,
    scope: NotesScope,
    store: &DemoStore,
    matched_by_fts: bool,
) -> ListRow {
    let mut blob = String::new();
    blob.push_str(&n.title);
    blob.push(' ');
    blob.push_str(&n.excerpt);
    if !matched_by_fts
        && !store.notes_live_mode
        && let Some(loaded) = store.notes.loaded_notes.get(&n.id)
    {
        blob.push(' ');
        blob.push_str(&loaded.body);
    }
    let mut row = ListRow::new(&n.id, &n.title)
        .subtitle(&n.excerpt)
        .meta(&n.time_label)
        .target(NavTarget::new("notes.editor", &n.id, &n.title))
        .search_blob(blob)
        .with_field_tag("in", scope.arg());
    row.server_matched = matched_by_fts;
    row.server_ordered = matched_by_fts;
    row
}

pub(super) fn render_view(panel: &PanelInstance, store: &DemoStore) -> PanelView {
    match &panel.state {
        PanelState::NotesList {
            scope,
            list,
            confirm_perm_delete_keys,
            confirm_empty_trash_keys,
        } => {
            let eff_scope = effective_notes_scope(*scope, &list.filter_text);
            let (rows, tags) = list_source(panel.id.0, *scope, &list.filter_text, store);
            let total_in_scope = match eff_scope {
                NotesScope::Active => store.notes.active_notes.len(),
                NotesScope::Trash => store.notes.trashed_notes.len(),
            };
            let trash_count = store.notes.trashed_notes.len();

            let lv = list.project(&rows, &tags);

            let target_keys = list.action_target_keys(&rows, &tags);
            let has_targets = !target_keys.is_empty();
            let perm_delete_armed =
                !confirm_perm_delete_keys.is_empty() && *confirm_perm_delete_keys == target_keys;
            let all_trashed_ids: Vec<String> = store
                .notes
                .trashed_notes
                .iter()
                .map(|n| n.id.clone())
                .collect();
            let empty_trash_armed = !confirm_empty_trash_keys.is_empty()
                && *confirm_empty_trash_keys == all_trashed_ids;
            let count_label = if total_in_scope == 1 {
                "1 note".into()
            } else {
                format!("{total_in_scope} notes")
            };

            let mut stats = vec![InlineStat {
                label: match eff_scope {
                    NotesScope::Active => "active".into(),
                    NotesScope::Trash => "trashed".into(),
                },
                value: count_label,
                tone: Tone::Neutral,
            }];
            if eff_scope == NotesScope::Active && trash_count > 0 {
                stats.push(InlineStat {
                    label: "trash".into(),
                    value: trash_count.to_string(),
                    tone: Tone::Neutral,
                });
            }

            let mut actions = Vec::new();
            match eff_scope {
                NotesScope::Active => {
                    actions.push(PanelAction::new("notes.new", "New Note").shortcut("n"));
                    actions.push(
                        PanelAction::new(
                            "notes.trash",
                            if list.marked_count() > 1 {
                                format!("Trash ({})", list.marked_count())
                            } else {
                                "Trash".into()
                            },
                        )
                        .shortcut("⌘⌫")
                        .tone(Tone::Alert)
                        .enabled(has_targets),
                    );
                    actions.push(
                        PanelAction::new(
                            "notes.toggle_trash",
                            if trash_count > 0 {
                                format!("Trash ({trash_count})")
                            } else {
                                "Trash".into()
                            },
                        )
                        .shortcut("g"),
                    );
                }
                NotesScope::Trash => {
                    actions.push(
                        PanelAction::new(
                            "notes.restore",
                            if list.marked_count() > 1 {
                                format!("Restore ({})", list.marked_count())
                            } else {
                                "Restore".into()
                            },
                        )
                        .shortcut("r")
                        .enabled(has_targets),
                    );
                    actions.push(
                        PanelAction::new(
                            "notes.perm_delete",
                            if perm_delete_armed {
                                "Confirm Delete Forever".into()
                            } else if list.marked_count() > 1 {
                                format!("Delete Forever ({})", list.marked_count())
                            } else {
                                "Delete Forever".into()
                            },
                        )
                        .shortcut("⌘⌫")
                        .tone(Tone::Alert)
                        .enabled(has_targets),
                    );
                    if total_in_scope > 0 {
                        actions.push(
                            PanelAction::new(
                                "notes.empty_trash",
                                if empty_trash_armed {
                                    "Confirm Empty Trash"
                                } else {
                                    "Empty Trash"
                                },
                            )
                            .tone(Tone::Alert),
                        );
                    }
                    actions.push(PanelAction::new("notes.toggle_trash", "Notes").shortcut("g"));
                }
            }

            let sql = match eff_scope {
                NotesScope::Active => SqlQuery {
                    name: "active_notes".into(),
                    sql: "SELECT id, title, substr(body, 1, 200) AS excerpt, updated_ms FROM notes WHERE trashed_ms IS NULL AND deleted_ms IS NULL ORDER BY updated_ms DESC, id DESC LIMIT 50;".into(),
                    rows_returned: rows.len(),
                },
                NotesScope::Trash => SqlQuery {
                    name: "trashed_notes".into(),
                    sql: "SELECT id, title, substr(body, 1, 200) AS excerpt, trashed_ms FROM notes WHERE trashed_ms IS NOT NULL AND deleted_ms IS NULL ORDER BY trashed_ms DESC, id DESC LIMIT 50;".into(),
                    rows_returned: rows.len(),
                },
            };

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Notes".into(),
                eyebrow: "NOTES".into(),
                title: eff_scope.title().into(),
                about: match eff_scope {
                    NotesScope::Active => format!(
                        "Synced plain-Markdown notes ({total_in_scope} active), ordered most recently edited first."
                    ),
                    NotesScope::Trash => format!(
                        "Trashed notes ({total_in_scope}). Restore back to Notes or permanently delete."
                    ),
                },
                max_width: panel.max_width,
                document: UiDocument::new(vec![
                    Brick::Header {
                        eyebrow: None,
                        title: eff_scope.title().into(),
                        stats,
                    },
                    Brick::ListView(lv),
                ]),
                actions,
                sql_queries: vec![sql],
                supports_local_undo: false,
                is_editable: false,
                custom_panel_generation: 0,
            }
        }
        PanelState::NotesEditor {
            note_id,
            loaded,
            base_revision,
            mode,
            undo,
            save_status,
            trashed,
            permanently_deleted,
            not_found_transient,
            conflict_remote,
            confirm_perm_delete_rev,
            cached_spans_text,
            cached_spans,
            last_restored_cursor,
            restored_cursor_epoch,
            ..
        } => {
            let title = panel_title(&panel.state, store);
            let body_text = undo.current_text();
            let body_bytes = body_text.len();
            let editable = *loaded
                && !*permanently_deleted
                && !*not_found_transient
                && !*trashed
                && *mode == NoteViewMode::Source;
            let current_rev = base_revision
                .clone()
                .or_else(|| store.notes_committed_revs.get(note_id).cloned())
                .or_else(|| {
                    store
                        .notes
                        .loaded_notes
                        .get(note_id)
                        .map(|n| n.revision.clone())
                })
                .unwrap_or_else(|| compute_note_revision(note_id, body_text));
            let editor_perm_delete_armed =
                confirm_perm_delete_rev.as_deref() == Some(current_rev.as_str());

            let mut bricks = Vec::new();
            if *permanently_deleted {
                bricks.push(Brick::Header {
                    eyebrow: None,
                    title: "Deleted Note".into(),
                    stats: Vec::new(),
                });
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Alert),
                    content: "This note was permanently deleted and cannot be edited.".into(),
                }]));
            } else if *not_found_transient {
                bricks.push(Brick::Header {
                    eyebrow: None,
                    title: "Note Unavailable".into(),
                    stats: Vec::new(),
                });
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Callout(Tone::Neutral),
                    content: "This note is not on this device yet — it may still be syncing."
                        .into(),
                }]));
            } else {
                if *trashed {
                    bricks.push(Brick::Text(vec![TextRunBlock {
                        kind: TextKind::Callout(Tone::Neutral),
                        content: "This note is in Trash — restore it to edit.".into(),
                    }]));
                }

                match mode {
                    NoteViewMode::Source => {
                        let spans: Vec<SourceStyleSpan> = if !*loaded {
                            Vec::new()
                        } else if cached_spans_text == body_text
                            || body_bytes > crate::notes_model::SYNC_SPAN_PARSE_MAX_BYTES
                        {
                            crate::notes_model::clamp_style_spans(body_text, cached_spans)
                        } else {
                            markdown_source_spans(body_text)
                        };

                        // Keep normal autosave completely quiet (no dangling/flickering "Saving… / Saved"
                        // chrome). Surface only actionable states: inline error banner or >=200 KiB size cap.
                        let (status_text, err_text) = if !*loaded || *trashed {
                            (String::new(), None)
                        } else {
                            let err = match save_status {
                                NoteSaveStatus::Error(err) => Some(err.clone()),
                                NoteSaveStatus::Saving | NoteSaveStatus::Saved => None,
                            };
                            let size_warn = if body_bytes >= NOTE_SIZE_WARN_BYTES {
                                let kib = body_bytes.div_ceil(1024);
                                let max_kib = MAX_NOTE_BYTES / 1024;
                                format!("{kib} / {max_kib} KiB")
                            } else {
                                String::new()
                            };
                            (size_warn, err)
                        };

                        bricks.push(Brick::Editor {
                            label: "NOTE".into(),
                            content: body_text.to_string(),
                            placeholder: if !*loaded {
                                "Loading note…".into()
                            } else {
                                "Write in Markdown…".into()
                            },
                            status: status_text,
                            can_undo: undo.can_undo() && editable,
                            can_redo: undo.can_redo() && editable,
                            presentation: EditorPresentation::Document,
                            syntax: EditorSyntax::MarkdownSource,
                            style_spans: spans,
                            read_only: !*loaded || *trashed || *permanently_deleted,
                            error: err_text,
                            restored_selection: if *loaded { *last_restored_cursor } else { None },
                            restored_selection_epoch: if *loaded { *restored_cursor_epoch } else { 0 },
                        });
                    }
                    NoteViewMode::Read => {
                        let time_label = store
                            .notes
                            .loaded_notes
                            .get(note_id)
                            .map(|n| n.time_label.clone())
                            .or_else(|| find_summary(store, note_id).map(|s| s.time_label.clone()))
                            .unwrap_or_default();
                        let mut stats = Vec::new();
                        if !time_label.is_empty() {
                            stats.push(InlineStat {
                                label: "updated".into(),
                                value: time_label,
                                tone: Tone::Neutral,
                            });
                        }
                        bricks.push(Brick::Header {
                            eyebrow: None,
                            title: title.clone(),
                            stats,
                        });
                        if body_text.trim().is_empty() {
                            bricks.push(Brick::Text(vec![TextRunBlock {
                                kind: TextKind::Body,
                                content: "Empty note.".into(),
                            }]));
                        } else {
                            bricks.push(Brick::RichDocument(parse_markdown_to_rich_doc(body_text)));
                        }
                    }
                }
            }

            let mut actions = Vec::new();
            if !*permanently_deleted && !*not_found_transient {
                if conflict_remote.is_some() {
                    actions.push(
                        PanelAction::new("notes.conflict_keep_mine", "Overwrite Remote")
                            .tone(Tone::Alert),
                    );
                    actions.push(PanelAction::new(
                        "notes.conflict_take_remote",
                        "Reload External",
                    ));
                }
                if *trashed {
                    actions.push(
                        PanelAction::new("notes.editor_restore", "Restore")
                            .shortcut("r")
                            .preview_shortcut("⇧R"),
                    );
                    actions.push(
                        PanelAction::new(
                            "notes.editor_perm_delete",
                            if editor_perm_delete_armed {
                                "Confirm Delete Forever"
                            } else {
                                "Delete Forever"
                            },
                        )
                        .shortcut("⇧⌘⌫")
                        .tone(Tone::Alert)
                        .enabled(*loaded),
                    );
                    actions.push(
                        PanelAction::new(
                            "notes.toggle_mode",
                            match mode {
                                NoteViewMode::Source => "Read",
                                NoteViewMode::Read => "Source",
                            },
                        )
                        .shortcut("⌘E")
                        .preview_shortcut("⇧V")
                        .enabled(*loaded),
                    );
                    actions.push(
                        PanelAction::new("notes.copy_markdown", "Copy Markdown")
                            .shortcut("⇧⌘C")
                            .enabled(*loaded),
                    );
                } else {
                    actions.push(
                        PanelAction::new(
                            "notes.toggle_mode",
                            match mode {
                                NoteViewMode::Source => "Read",
                                NoteViewMode::Read => "Edit",
                            },
                        )
                        .shortcut("⌘E")
                        .preview_shortcut("⇧V")
                        .enabled(*loaded),
                    );
                    actions.push(PanelAction::new("notes.new", "New Note").shortcut("n"));
                    actions.push(
                        PanelAction::new("notes.copy_markdown", "Copy Markdown")
                            .shortcut("⇧⌘C")
                            .enabled(*loaded),
                    );
                    actions.push(
                        PanelAction::new("notes.editor_trash", "Trash")
                            .shortcut("⇧⌘⌫")
                            .tone(Tone::Alert),
                    );
                }
            }

            let sql_queries = if !*permanently_deleted {
                vec![SqlQuery {
                    name: "load_note".into(),
                    sql: format!(
                        "SELECT id, title, body, revision, created_ms, updated_ms, trashed_ms FROM notes WHERE id = '{}' AND deleted_ms IS NULL;",
                        sql_escape(note_id)
                    ),
                    rows_returned: 1,
                }]
            } else {
                Vec::new()
            };

            let rev = current_rev;
            let mode_label = match mode {
                NoteViewMode::Source => "source",
                NoteViewMode::Read => "read",
            };

            PanelView {
                id: panel.id,
                key: panel.key.clone(),
                kind_label: "Notes".into(),
                eyebrow: "NOTES".into(),
                title: title.clone(),
                about: format!(
                    "Markdown note “{title}” ({mode_label} mode, {} bytes, revision {rev}).",
                    body_bytes
                ),
                max_width: panel.max_width,
                document: UiDocument::new(bricks),
                actions,
                sql_queries,
                supports_local_undo: editable,
                is_editable: editable,
                custom_panel_generation: 0,
            }
        }
        _ => super::empty_panel_view(panel, "Notes"),
    }
}

pub(super) fn execute_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
) -> ActionOutcome {
    match &mut panel.state {
        PanelState::NotesList {
            scope,
            list,
            confirm_perm_delete_keys,
            confirm_empty_trash_keys,
        } => {
            if action_id != "notes.perm_delete" {
                confirm_perm_delete_keys.clear();
            }
            if action_id != "notes.empty_trash" {
                confirm_empty_trash_keys.clear();
            }
            let eff_scope = effective_notes_scope(*scope, &list.filter_text);

            match action_id {
                "notes.toggle_trash" => {
                    let next = match eff_scope {
                        NotesScope::Active => NotesScope::Trash,
                        NotesScope::Trash => NotesScope::Active,
                    };
                    *scope = next;
                    panel.key = PanelKey::new("notes.list", next.arg());
                    list.clear_marks();
                    list.clear_filter();
                    list.cursor_key = None;
                    store.notes_search_results.remove(&panel.id.0);
                    store.notes_search_desired.remove(&panel.id.0);
                    ActionOutcome::none()
                }
                "notes.trash" => {
                    let (rows, tags) = list_source(panel.id.0, *scope, &list.filter_text, store);
                    let target_keys = list.action_target_keys(&rows, &tags);
                    if target_keys.is_empty() {
                        return ActionOutcome::none();
                    }
                    let next_target = list.advance_past_removed(&target_keys, &rows, &tags);
                    list.clear_marks();
                    optimistic_trash_notes(store, &target_keys);
                    ActionOutcome::advance_preview(next_target).with_effect(Effect::NotesTrash {
                        note_ids: target_keys,
                    })
                }
                "notes.restore" => {
                    let (rows, tags) = list_source(panel.id.0, *scope, &list.filter_text, store);
                    let target_keys = list.action_target_keys(&rows, &tags);
                    if target_keys.is_empty() {
                        return ActionOutcome::none();
                    }
                    let next_target = list.advance_past_removed(&target_keys, &rows, &tags);
                    list.clear_marks();
                    optimistic_restore_notes(store, &target_keys);
                    ActionOutcome::advance_preview(next_target).with_effect(Effect::NotesRestore {
                        note_ids: target_keys,
                    })
                }
                "notes.perm_delete" => {
                    let (rows, tags) = list_source(panel.id.0, *scope, &list.filter_text, store);
                    let target_keys = list.action_target_keys(&rows, &tags);
                    if target_keys.is_empty() {
                        confirm_perm_delete_keys.clear();
                        return ActionOutcome::none();
                    }
                    if *confirm_perm_delete_keys != target_keys {
                        *confirm_perm_delete_keys = target_keys;
                        return ActionOutcome::none();
                    }
                    confirm_perm_delete_keys.clear();
                    let next_target = list.advance_past_removed(&target_keys, &rows, &tags);
                    list.clear_marks();
                    optimistic_permanent_delete_notes(store, &target_keys);
                    ActionOutcome::advance_preview(next_target).with_effect(
                        Effect::NotesPermanentDelete {
                            note_ids: target_keys,
                        },
                    )
                }
                "notes.empty_trash" => {
                    let trashed_ids: Vec<String> = store
                        .notes
                        .trashed_notes
                        .iter()
                        .map(|n| n.id.clone())
                        .collect();
                    if trashed_ids.is_empty() {
                        confirm_empty_trash_keys.clear();
                        return ActionOutcome::none();
                    }
                    if *confirm_empty_trash_keys != trashed_ids {
                        *confirm_empty_trash_keys = trashed_ids;
                        return ActionOutcome::none();
                    }
                    confirm_empty_trash_keys.clear();
                    list.clear_marks();
                    list.cursor_key = None;
                    optimistic_permanent_delete_notes(store, &trashed_ids);
                    ActionOutcome::advance_preview(None).with_effect(Effect::NotesEmptyTrash {
                        note_ids: trashed_ids,
                    })
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::NotesEditor {
            note_id,
            loaded,
            base_revision,
            mode,
            undo,
            dirty,
            trashed,
            permanently_deleted,
            confirm_perm_delete_rev,
            ..
        } => {
            if action_id != "notes.editor_perm_delete" {
                *confirm_perm_delete_rev = None;
            }
            if *permanently_deleted {
                return ActionOutcome::none();
            }

            match action_id {
                "notes.toggle_mode" => {
                    if !*loaded {
                        return ActionOutcome::none();
                    }
                    *mode = match mode {
                        NoteViewMode::Source => NoteViewMode::Read,
                        NoteViewMode::Read => NoteViewMode::Source,
                    };
                    let mut out = ActionOutcome::none();
                    if *mode == NoteViewMode::Read && *dirty && store.notes_live_mode {
                        out = out.with_effect(Effect::NotesFlush {
                            note_id: Some(note_id.clone()),
                            on_close: false,
                        });
                    }
                    out
                }
                "notes.copy_markdown" => {
                    if !*loaded {
                        return ActionOutcome::none();
                    }
                    let body = undo.current_text().to_string();
                    let title = derive_note_title(&body);
                    ActionOutcome::none().with_effect(Effect::CopyToClipboard {
                        label: format!("Note: {title}"),
                        text: body,
                    })
                }
                "notes.editor_trash" => {
                    if *trashed {
                        return ActionOutcome::none();
                    }
                    let nid = note_id.clone();
                    *trashed = true;
                    *dirty = false;
                    optimistic_trash_notes(store, std::slice::from_ref(&nid));
                    ActionOutcome::item_removed(nid.clone()).with_effect(Effect::NotesTrash {
                        note_ids: vec![nid],
                    })
                }
                "notes.editor_restore" => {
                    if !*trashed {
                        return ActionOutcome::none();
                    }
                    let nid = note_id.clone();
                    *trashed = false;
                    optimistic_restore_notes(store, std::slice::from_ref(&nid));
                    ActionOutcome::item_removed(nid.clone()).with_effect(Effect::NotesRestore {
                        note_ids: vec![nid],
                    })
                }
                "notes.editor_perm_delete" => {
                    if !*trashed || !*loaded {
                        return ActionOutcome::none();
                    }
                    let cur_rev = base_revision
                        .clone()
                        .or_else(|| {
                            store
                                .notes
                                .loaded_notes
                                .get(note_id)
                                .map(|n| n.revision.clone())
                        })
                        .unwrap_or_else(|| compute_note_revision(note_id, undo.current_text()));
                    if confirm_perm_delete_rev.as_deref() != Some(cur_rev.as_str()) {
                        *confirm_perm_delete_rev = Some(cur_rev);
                        return ActionOutcome::none();
                    }
                    *confirm_perm_delete_rev = None;
                    let nid = note_id.clone();
                    *permanently_deleted = true;
                    *dirty = false;
                    optimistic_permanent_delete_notes(store, std::slice::from_ref(&nid));
                    ActionOutcome::item_removed(nid.clone()).with_effect(
                        Effect::NotesPermanentDelete {
                            note_ids: vec![nid],
                        },
                    )
                }
                _ => ActionOutcome::none(),
            }
        }
        _ => ActionOutcome::none(),
    }
}

pub(crate) fn optimistic_trash_notes(store: &mut DemoStore, ids: &[String]) {
    let mut moved = Vec::new();
    store.notes.active_notes.retain(|n| {
        if ids.iter().any(|id| id == &n.id) {
            let mut copy = n.clone();
            copy.trashed_ms = Some(copy.updated_ms.max(1));
            copy.time_label = "Just now".into();
            moved.push(copy);
            false
        } else {
            true
        }
    });
    for m in moved.into_iter().rev() {
        store.notes.trashed_notes.insert(0, m);
    }
    for id in ids {
        if let Some(rec) = store.notes.loaded_notes.get_mut(id) {
            rec.trashed_ms = Some(rec.updated_ms.max(1));
        }
    }
}

pub(crate) fn optimistic_restore_notes(store: &mut DemoStore, ids: &[String]) {
    let mut moved = Vec::new();
    store.notes.trashed_notes.retain(|n| {
        if ids.iter().any(|id| id == &n.id) {
            let mut copy = n.clone();
            copy.trashed_ms = None;
            moved.push(copy);
            false
        } else {
            true
        }
    });
    for m in moved {
        store.notes.active_notes.push(m);
    }
    store
        .notes
        .active_notes
        .sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| b.id.cmp(&a.id)));
    for id in ids {
        if let Some(rec) = store.notes.loaded_notes.get_mut(id) {
            rec.trashed_ms = None;
        }
    }
}

pub(crate) fn optimistic_permanent_delete_notes(store: &mut DemoStore, ids: &[String]) {
    store
        .notes
        .active_notes
        .retain(|n| !ids.iter().any(|id| id == &n.id));
    store
        .notes
        .trashed_notes
        .retain(|n| !ids.iter().any(|id| id == &n.id));
    for id in ids {
        store.notes.loaded_notes.remove(id);
    }
}

/// Updates an active note's optimistic summary in `DemoStore` when typed locally.
pub(crate) fn optimistic_update_note_body(store: &mut DemoStore, note_id: &str, body: &str, now_ms: i64) {
    let title = derive_note_title(body);
    let excerpt = derive_note_excerpt(body);
    if let Some(s) = store
        .notes
        .active_notes
        .iter_mut()
        .find(|n| n.id == note_id)
    {
        s.title = title.clone();
        s.excerpt = excerpt.clone();
        s.updated_ms = now_ms;
        s.time_label = "Just now".into();
        s.body_bytes = body.len();
    }
    // In live mode, keep `loaded_notes` strictly at committed DB `(body, revision)` pairs so a
    // newly opened peer editor never seeds an uncommitted revision as its CAS baseline (and live
    // open peers inherit uncommitted edits directly via `sync_new_note_editor_from_peer`).
    if !store.notes_live_mode
        && let Some(rec) = store.notes.loaded_notes.get_mut(note_id)
    {
        let rev = compute_note_revision(note_id, body);
        rec.title = title;
        rec.body = body.to_string();
        rec.excerpt = excerpt;
        rec.revision = rev;
        rec.updated_ms = now_ms;
        rec.time_label = "Just now".into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ShellState;
    use crate::ui::Brick;

    #[test]
    fn notes_list_create_edit_undo_read_toggle_trash_undo_alert_and_permanent_delete() {
        let mut state = ShellState::demo();
        state.launch_into_new_locus(PanelKey::new("notes.list", "active"));
        let list_pid = state.focused_panel_id().unwrap();
        let view = state.panel_view(list_pid).unwrap();
        assert_eq!(view.title, "Notes");
        assert!(view.actions.iter().any(|a| a.id == "notes.new"));

        // 1. Create a new note -> focuses notes.editor immediately
        state.run_panel_action(list_pid, "notes.new");
        let ed_pid = state.focused_panel_id().unwrap();
        assert_ne!(ed_pid, list_pid);
        assert_eq!(state.panels[&ed_pid].key.kind, "notes.editor");

        // 2. Type Markdown source -> derives title, updates CommonMark spans, supports burst undo/redo
        assert!(state.edit_note_text_with_cursor(
            ed_pid,
            "# Draft Plan\n\nShip **bold** *notes*.".into(),
            36,
            36,
            1000,
            true,
        ));
        let ed_view = state.panel_view(ed_pid).unwrap();
        assert_eq!(ed_view.title, "Draft Plan");
        let has_doc_editor = ed_view.document.bricks.iter().any(|b| {
            matches!(
                b,
                Brick::Editor {
                    presentation: EditorPresentation::Document,
                    syntax: EditorSyntax::MarkdownSource,
                    style_spans,
                    ..
                } if !style_spans.is_empty()
            )
        });
        assert!(has_doc_editor, "expected Document MarkdownSource Editor with spans");

        // Local undo restores previous empty text and caret
        state.dispatch_local_undo();
        assert_eq!(state.panels[&ed_pid].editor_text(), Some(""));
        assert_eq!(state.take_note_restored_cursor(ed_pid), Some((0, 0)));
        state.dispatch_local_redo();
        assert_eq!(
            state.panels[&ed_pid].editor_text(),
            Some("# Draft Plan\n\nShip **bold** *notes*.")
        );

        // 3. Toggle to Rendered Read mode (`V`) -> renders RichDocument
        state.run_panel_action(ed_pid, "notes.toggle_mode");
        let read_view = state.panel_view(ed_pid).unwrap();
        assert!(read_view
            .document
            .bricks
            .iter()
            .any(|b| matches!(b, Brick::RichDocument(_))));
        assert!(!read_view.is_editable);
        // Toggle back to Source
        state.run_panel_action(ed_pid, "notes.toggle_mode");
        assert!(state.panel_view(ed_pid).unwrap().is_editable);

        // 4. Reject >256 KiB edits cleanly without corrupting body
        let huge = "x".repeat(MAX_NOTE_BYTES + 10);
        assert!(!state.edit_note_text_with_cursor(ed_pid, huge, 0, 0, 2000, true));
        assert_eq!(
            state.panels[&ed_pid].editor_text(),
            Some("# Draft Plan\n\nShip **bold** *notes*.")
        );

        // 5. External agent/sync update pushes onto local undo stack so user can Cmd+Z it
        let nid = state.panels[&ed_pid].key.arg.clone();
        let ext_rec = NoteRecord {
            id: nid.clone(),
            title: "Agent Rewrite".into(),
            body: "# Agent Rewrite\n\nRefined by assistant.".into(),
            excerpt: "Refined by assistant.".into(),
            revision: compute_note_revision(&nid, "# Agent Rewrite\n\nRefined by assistant."),
            created_ms: 1000,
            updated_ms: 2000,
            trashed_ms: None,
            deleted_ms: None,
            time_label: "Just now".into(),
        };
        state.apply_external_note_updated(&nid, Some(ext_rec), false, None);
        assert_eq!(
            state.panels[&ed_pid].editor_text(),
            Some("# Agent Rewrite\n\nRefined by assistant.")
        );
        state.dispatch_local_undo();
        assert_eq!(
            state.panels[&ed_pid].editor_text(),
            Some("# Draft Plan\n\nShip **bold** *notes*.")
        );

        // 6. Trash from editor -> raises Bottom Bar Undo alert & moves note to Trash
        state.run_panel_action(ed_pid, "notes.editor_trash");
        assert!(state.store.notes.trashed_notes.iter().any(|n| n.id == nid));
        assert!(!state.store.notes.active_notes.iter().any(|n| n.id == nid));
        let alert_id = state
            .global_alerts
            .iter()
            .find(|a| matches!(a.action, crate::state::GlobalAlertAction::RestoreTrashedNotes { .. }))
            .expect("Trash Undo alert must be raised")
            .id;

        // Triggering Undo alert restores note cleanly
        state.trigger_global_alert(alert_id);
        assert!(state.store.notes.active_notes.iter().any(|n| n.id == nid));
        assert!(!state.store.notes.trashed_notes.iter().any(|n| n.id == nid));

        // 7. Trash from list, switch to Trash, 2-step permanent delete
        state.focus_panel(list_pid);
        state.run_panel_action(list_pid, "notes.trash");
        state.run_panel_action(list_pid, "notes.toggle_trash");
        assert_eq!(state.panel_view(list_pid).unwrap().title, "Notes · Trash");
        // First click arms confirmation; second deletes permanently
        state.run_panel_action(list_pid, "notes.perm_delete");
        assert!(!state.store.notes.trashed_notes.is_empty());
        state.run_panel_action(list_pid, "notes.perm_delete");
        assert!(state.store.notes.trashed_notes.is_empty());

        // 8. Remote tombstone locks any open editor read-only
        let open_ed = state.create_and_open_note_from(None);
        let doomed_id = state.panels[&open_ed].key.arg.clone();
        state.apply_external_note_updated(&doomed_id, None, true, None);
        let dead_view = state.panel_view(open_ed).unwrap();
        assert_eq!(dead_view.title, "Deleted Note");
        assert!(!dead_view.is_editable);
    }

    #[test]
    fn launcher_notes_new_creates_and_focuses_editor_and_panel_links_parse() {
        let mut state = ShellState::demo();
        state.launch_into_new_locus(PanelKey::new("notes.new", ""));
        let pid = state.focused_panel_id().unwrap();
        assert_eq!(state.panels[&pid].key.kind, "notes.editor");

        assert_eq!(
            crate::panel::parse_superapp_panel_link("superapp://panel/notes.list"),
            Some(("notes.list".into(), "active".into()))
        );
        assert_eq!(
            crate::panel::parse_superapp_panel_link("superapp://panel/notes.editor/abc-123"),
            Some(("notes.editor".into(), "abc-123".into()))
        );
    }
}

