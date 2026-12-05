//! ShellState operations for the Files browser, Universal File Viewer, in-app Picker Mode,
//! Mail attachment viewing, external Drag-and-Drop, media one-at-a-time coordination,
//! Files-scoped undo/redo, and `FilesEngine` event ingestion.

use std::collections::{BTreeSet, HashSet};

use crate::apps::PanelState;
use crate::apps::files::{
    dir_list_source, format_files_card_arg, format_files_dir_arg,
};
use crate::effects::Effect;
use crate::files_model::{
    FileCardAttachmentMeta, FileCardData, FileViewerContent, FilesClipboardOp, FilesDirListing,
    FilesOpKind, FilesRunOutcome, FilesRunProgress, FilesUndoState, GoToResolution, PathBarMode,
    PathCompletionItem, PickerErrand, PickerTarget, ViewerFitMode, display_basename,
    display_parent, is_display_root, normalize_opaque_display_path, normalize_user_path_input,
    validate_entry_name,
};
use crate::panel::{PanelId, PanelKey};
use crate::ui::{NavTarget, Tone};

use super::{GlobalAlertAction, ShellState};

const MAIL_ATTACH_MAX_BYTES: u64 = 25 * 1024 * 1024;

impl ShellState {
    /// Enables live filesystem mode (disables static demo fallback so `FilesEngine` hydrates all dirs/cards).
    pub fn set_files_live_mode(&mut self, live: bool, trash_supported: bool, storage_granted: bool) {
        self.store.files.live_mode = live;
        self.store.files.undo.trash_supported = trash_supported;
        self.store.files.storage_permission_granted = storage_granted;
        if live {
            let old_doc_ids: Vec<u64> = self
                .store
                .files
                .cards
                .values()
                .filter_map(|c| match c.viewer {
                    FileViewerContent::Pdf { doc_id, .. } => Some(doc_id),
                    _ => None,
                })
                .collect();
            self.store.files.dirs.clear();
            self.store.files.cards.clear();
            self.store.files.dir_revisions.clear();
            self.store.files.in_flight_dirs.clear();
            self.store.files.in_flight_cards.clear();
            for doc_id in old_doc_ids {
                self.effects.push(Effect::FilesClosePdfDoc { doc_id });
            }
            let next = self.store.files.write_counter.wrapping_add(1).max(1);
            self.store.files.write_counter = next;
            self.store.files.global_reset_rev = next;
            self.sync_files_panels();
        }
    }

    /// Updates Android `MANAGE_EXTERNAL_STORAGE` grant status and triggers immediate refresh when granted.
    pub fn set_files_storage_permission(&mut self, granted: bool) {
        if self.store.files.storage_permission_granted != granted {
            self.store.files.storage_permission_granted = granted;
            let next = self.store.files.write_counter.wrapping_add(1).max(1);
            self.store.files.write_counter = next;
            self.store.files.global_reset_rev = next;
            self.store.files.in_flight_dirs.clear();
            self.store.files.in_flight_cards.clear();
            if granted {
                self.store.files.dirs.clear();
            }
            self.sync_files_panels();
        }
    }

    /// Pre-removal Files teardown for any detached or closed panel:
    /// releases active/paused media decoders, clears in-flight Files requests & attachment
    /// links, and returns the closed `FilesCard` path (if any) so the caller can release
    /// unreferenced PDF doc handles after removing the panel from `self.panels`.
    pub(super) fn cleanup_files_state_before_remove(&mut self, id: PanelId) -> Option<String> {
        self.pending_attachment_panels.retain(|_, &mut pid| pid != id);
        self.store.files.in_flight_dirs.remove(&id.0);
        self.store.files.in_flight_cards.remove(&id.0);

        let removed_card_path = match self.panels.get(&id).map(|p| &p.state) {
            Some(PanelState::FilesCard { path, .. }) => Some(path.clone()),
            _ => None,
        };

        // Explicitly release any media session owned by this panel (even if currently paused!).
        if let Some(ref cpath) = removed_card_path {
            if let Some(card) = self.store.files.cards.get(cpath)
                && let FileViewerContent::Media {
                    media_id,
                    local_path,
                    ..
                } = &card.viewer
            {
                self.effects.push(Effect::FilesMediaControl {
                    panel_id: id.0,
                    media_id: *media_id,
                    local_path: local_path.clone(),
                    playing: false,
                    seek_ms: None,
                    release: true,
                });
            } else if self.store.files.active_media_panel == Some(id.0) {
                self.effects.push(Effect::FilesMediaControl {
                    panel_id: id.0,
                    media_id: 0,
                    local_path: String::new(),
                    playing: false,
                    seek_ms: None,
                    release: true,
                });
            }
            if self.store.files.active_media_panel == Some(id.0) {
                self.store.files.active_media_panel = None;
            }
        } else if self.store.files.active_media_panel == Some(id.0) {
            self.pause_all_files_media(None);
        }

        removed_card_path
    }

    pub(super) fn maybe_release_unreferenced_card(&mut self, card_path: &str) {
        if !self.store.files.live_mode {
            return;
        }
        let still_referenced = self.panels.values().any(|p| {
            matches!(&p.state, PanelState::FilesCard { path, .. } if path == card_path)
        });
        if !still_referenced
            && let Some(old) = self.store.files.cards.remove(card_path)
            && let FileViewerContent::Pdf { doc_id, .. } = old.viewer
        {
            self.effects.push(Effect::FilesClosePdfDoc { doc_id });
        }
    }

    /// Pauses any currently playing media panel that is no longer visible in the active Locus
    /// (e.g. switched Locus, closed Sidebar, switched Sidebar tab, or covered by Fullscreen).
    pub(super) fn pause_hidden_files_media(&mut self) {
        let Some(active_pid_raw) = self.store.files.active_media_panel else {
            return;
        };
        let active_pid = PanelId(active_pid_raw);
        let Some((l_idx, side, _)) = self.locate_panel(active_pid) else {
            self.pause_all_files_media(None);
            return;
        };
        if l_idx != self.safe_active_locus_idx() {
            self.pause_all_files_media(None);
            return;
        }
        if let Some(fs_pid) = self.active_fullscreen_panel()
            && fs_pid != active_pid
        {
            self.pause_all_files_media(None);
            return;
        }
        if let Some(s_idx) = side {
            let locus = &self.loci[l_idx];
            let visible_in_sidebar = locus.sidebar_open
                && locus.active_sidebar == s_idx
                && locus
                    .sidebar
                    .get(s_idx)
                    .and_then(|h| h.focused_panel())
                    == Some(active_pid);
            if !visible_in_sidebar {
                self.pause_all_files_media(None);
            }
        }
    }

    /// Synchronizes open `files.dir` & `files.card` panels:
    /// - updates `is_preview_child` and live `PickerErrand` bindings,
    /// - dispatches missing/stale `FilesListDir` / `FilesLoadCard` effects using per-directory
    ///   revisions and in-flight deduplication (preventing reload storms and identity churn),
    /// - updates the active watched directory set via `FilesWatchDirs`.
    pub fn sync_files_panels(&mut self) {
        let mut preview_child_ids: HashSet<PanelId> = HashSet::new();
        for locus in &self.loci {
            if let Some(pid) = locus.main.preview_panel() {
                preview_child_ids.insert(pid);
            }
        }

        // Resolve live errands for every active asker panel (validating ancestry linkage!).
        let panel_ids: Vec<PanelId> = self.panels.keys().copied().collect();
        struct PendingCardLoad {
            panel_id: u64,
            request_id: u64,
            path: String,
            attachment_meta: Option<FileCardAttachmentMeta>,
            existing_fingerprint: Option<crate::files_model::FileFingerprint>,
            target_rev: u64,
        }
        let mut to_list: Vec<(u64, u64, String, u64)> = Vec::new();
        let mut to_load_card: Vec<PendingCardLoad> = Vec::new();
        let mut watch_dirs: BTreeSet<String> = BTreeSet::new();
        let live = self.store.files.live_mode;
        let global_rev = self.store.files.global_reset_rev;

        for pid in panel_ids {
            let pick_asker = match self.panels.get(&pid).map(|p| &p.state) {
                Some(PanelState::FilesDir { pick_asker_id, .. })
                | Some(PanelState::FilesCard { pick_asker_id, .. }) => *pick_asker_id,
                _ => None,
            };
            let resolved_errand =
                pick_asker.and_then(|aid| self.resolve_picker_errand_for(pid, PanelId(aid)));
            let is_prev = preview_child_ids.contains(&pid);

            let Some(inst) = self.panels.get_mut(&pid) else {
                continue;
            };
            match &mut inst.state {
                PanelState::FilesDir {
                    dir_path,
                    pick_errand,
                    is_preview_child,
                    request_seq,
                    loaded_rev,
                    ..
                } => {
                    *is_preview_child = is_prev;
                    *pick_errand = resolved_errand;
                    watch_dirs.insert(dir_path.clone());
                    let target_rev = self.store.files.dir_rev(dir_path);
                    let cached = self.store.files.dirs.contains_key(dir_path);
                    let in_flight = self
                        .store
                        .files
                        .in_flight_dirs
                        .get(&pid.0)
                        .is_some_and(|(p, r, _)| p == dir_path && *r == target_rev);
                    let needs_load = live && !in_flight && (*loaded_rev < target_rev || !cached);
                    if needs_load {
                        *request_seq = request_seq.wrapping_add(1).max(1);
                        to_list.push((pid.0, *request_seq, dir_path.clone(), target_rev));
                    }
                }
                PanelState::FilesCard {
                    path,
                    attachment,
                    pick_errand,
                    request_seq,
                    loaded_rev,
                    ..
                } => {
                    *pick_errand = resolved_errand;
                    let target_rev = if attachment.is_some() {
                        global_rev
                    } else if let Some(parent) = display_parent(path) {
                        watch_dirs.insert(parent.clone());
                        self.store.files.dir_rev(&parent)
                    } else {
                        global_rev
                    };
                    let cached_card = self.store.files.cards.get(path);
                    let cached = cached_card.is_some();
                    let existing_fp = cached_card.and_then(|c| c.fingerprint);
                    let in_flight = self
                        .store
                        .files
                        .in_flight_cards
                        .get(&pid.0)
                        .is_some_and(|(p, r, _)| p == path && *r == target_rev);
                    let needs_load = live && !in_flight && (*loaded_rev < target_rev || !cached);
                    if needs_load {
                        *request_seq = request_seq.wrapping_add(1).max(1);
                        to_load_card.push(PendingCardLoad {
                            panel_id: pid.0,
                            request_id: *request_seq,
                            path: path.clone(),
                            attachment_meta: attachment.clone(),
                            existing_fingerprint: existing_fp,
                            target_rev,
                        });
                    }
                }
                _ => {}
            }
        }

        for (panel_id, request_id, dir, target_rev) in to_list {
            self.store
                .files
                .in_flight_dirs
                .insert(panel_id, (dir.clone(), target_rev, request_id));
            self.effects.push(Effect::FilesListDir {
                panel_id,
                request_id,
                dir,
            });
        }
        for req in to_load_card {
            self.store
                .files
                .in_flight_cards
                .insert(req.panel_id, (req.path.clone(), req.target_rev, req.request_id));
            self.effects.push(Effect::FilesLoadCard {
                panel_id: req.panel_id,
                request_id: req.request_id,
                path: req.path,
                attachment_meta: req.attachment_meta,
                existing_fingerprint: req.existing_fingerprint,
            });
        }

        if live {
            let dirs_vec: Vec<String> = watch_dirs.into_iter().collect();
            if self.last_watched_file_dirs != dirs_vec {
                self.last_watched_file_dirs = dirs_vec.clone();
                self.effects.push(Effect::FilesWatchDirs { dirs: dirs_vec });
            }
        }
    }

    fn resolve_picker_errand(&self, asker_id: PanelId) -> Option<PickerErrand> {
        let asker = self.panels.get(&asker_id)?;
        match &asker.state {
            PanelState::MailDraft {
                draft,
                sent,
                restore_state,
                ..
            } if !*sent && *restore_state == crate::apps::DraftRestoreState::Ready => {
                Some(PickerErrand {
                    target: PickerTarget::MailDraft {
                        panel_id: asker_id.0,
                        draft_id: draft.id.clone(),
                    },
                    verb_label: "Attach".into(),
                    allow_files: true,
                    allow_dirs: false,
                    allow_multiple: true,
                    max_file_bytes: Some(MAIL_ATTACH_MAX_BYTES),
                })
            }
            _ => None,
        }
    }

    /// Validates BOTH that `asker_id` is still a valid unsent asker AND that `picker_id`
    /// remains joined as a descendant of `asker_id` in the same hierarchy (a detached picker
    /// cannot unexpectedly attach files to an unrelated draft).
    fn resolve_picker_errand_for(
        &self,
        picker_id: PanelId,
        asker_id: PanelId,
    ) -> Option<PickerErrand> {
        if !self.is_picker_linked_to_asker(picker_id, asker_id) {
            return None;
        }
        self.resolve_picker_errand(asker_id)
    }

    fn is_picker_linked_to_asker(&self, picker_id: PanelId, asker_id: PanelId) -> bool {
        let Some((l_idx, side, _)) = self.locate_panel(picker_id) else {
            return false;
        };
        let Some(h) = self.hierarchy_at(l_idx, side) else {
            return false;
        };
        let mut cur = picker_id;
        while let Some(parent) = h.parent_of(cur) {
            if parent == asker_id {
                return true;
            }
            let same_picker = match self.panels.get(&parent).map(|p| &p.state) {
                Some(PanelState::FilesDir {
                    pick_asker_id: Some(aid),
                    ..
                })
                | Some(PanelState::FilesCard {
                    pick_asker_id: Some(aid),
                    ..
                }) => *aid == asker_id.0,
                _ => false,
            };
            if same_picker {
                cur = parent;
            } else {
                return false;
            }
        }
        false
    }

    // -----------------------------------------------------------------------
    // PathBar interactive mutations (Breadcrumbs, Go To, New Dir, Rename, ConfirmDelete)
    // -----------------------------------------------------------------------

    /// Replaces a `files.dir` panel in place with `target_dir` (e.g., breadcrumb click or Go To).
    pub fn files_navigate_dir(&mut self, panel_id: PanelId, target_dir: String) -> bool {
        let Some(norm) = normalize_opaque_display_path(&target_dir) else {
            return false;
        };
        let pick_asker_id = match self.panels.get(&panel_id).map(|p| &p.state) {
            Some(PanelState::FilesDir { pick_asker_id, .. }) => *pick_asker_id,
            _ => return false,
        };
        self.store.files.in_flight_dirs.remove(&panel_id.0);
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesDir {
                dir_path,
                list,
                path_bar,
                status_message,
                status_is_error,
                loaded_rev,
                ..
            } = &mut inst.state
        {
            *dir_path = norm.clone();
            inst.key = PanelKey::new("files.dir", format_files_dir_arg(&norm, pick_asker_id));
            list.clear_filter();
            list.clear_marks();
            list.cursor_key = None;
            list.cursor_index = 0;
            *path_bar = PathBarMode::Breadcrumbs;
            *status_message = None;
            *status_is_error = false;
            *loaded_rev = 0;
            if pick_asker_id.is_none() {
                self.store.files.last_browsed_dir = norm;
            }
        }
        // Close any stale preview child pointing at the old directory's item.
        if let Some((l_idx, side, _)) = self.locate_panel(panel_id) {
            let child_to_drop = self
                .hierarchy_at(l_idx, side)
                .and_then(|h| h.child_of(panel_id))
                .map(|(cid, _)| cid);
            if let Some(cid) = child_to_drop {
                self.close_panel(cid);
            }
        }
        self.sync_files_panels();
        self.ensure_focused_files_dir_preview();
        true
    }

    /// Updates inline `PathBar` text (Go To / New Dir / Rename).
    pub fn files_set_path_bar_input(&mut self, panel_id: PanelId, input: String) -> bool {
        let mut complete_req: Option<(u64, String)> = None;
        let updated = if let Some(inst) = self.panels.get_mut(&panel_id) {
            match &mut inst.state {
                PanelState::FilesDir {
                    path_bar,
                    status_message,
                    path_bar_seq,
                    ..
                } => match path_bar {
                    PathBarMode::GoTo {
                        input: cur,
                        selected,
                        ..
                    } => {
                        *cur = input.clone();
                        *selected = 0;
                        *status_message = None;
                        *path_bar_seq = path_bar_seq.wrapping_add(1).max(1);
                        complete_req = Some((*path_bar_seq, input));
                        true
                    }
                    PathBarMode::NewDir { input: cur } => {
                        *cur = input;
                        *status_message = None;
                        true
                    }
                    PathBarMode::Rename {
                        input: cur,
                        select_all_once,
                    } => {
                        *cur = input;
                        *select_all_once = false;
                        *status_message = None;
                        true
                    }
                    _ => false,
                },
                PanelState::FilesCard {
                    path_bar:
                        PathBarMode::Rename {
                            input: cur,
                            select_all_once,
                        },
                    status_message,
                    ..
                } => {
                    *cur = input;
                    *select_all_once = false;
                    *status_message = None;
                    true
                }
                _ => false,
            }
        } else {
            false
        };

        if let Some((req_id, query)) = complete_req {
            self.effects.push(Effect::FilesCompletePath {
                panel_id: panel_id.0,
                request_id: req_id,
                input: query,
            });
        }
        updated
    }

    pub fn files_step_path_completion(&mut self, panel_id: PanelId, delta: isize) -> bool {
        let Some(inst) = self.panels.get_mut(&panel_id) else {
            return false;
        };
        let PanelState::FilesDir {
            path_bar:
                PathBarMode::GoTo {
                    completions,
                    selected,
                    ..
                },
            ..
        } = &mut inst.state
        else {
            return false;
        };
        if completions.is_empty() {
            return false;
        }
        let len = completions.len() as isize;
        let next = (*selected as isize + delta).rem_euclid(len) as usize;
        *selected = next;
        true
    }

    pub fn files_accept_path_completion(&mut self, panel_id: PanelId, idx: Option<usize>) -> bool {
        let picked = {
            let Some(inst) = self.panels.get(&panel_id) else {
                return false;
            };
            let PanelState::FilesDir {
                path_bar:
                    PathBarMode::GoTo {
                        completions,
                        selected,
                        ..
                    },
                ..
            } = &inst.state
            else {
                return false;
            };
            let i = idx.unwrap_or(*selected);
            completions.get(i).map(|c| c.value.clone())
        };
        if let Some(val) = picked {
            self.files_set_path_bar_input(panel_id, val)
        } else {
            false
        }
    }

    pub fn files_cancel_path_bar(&mut self, panel_id: PanelId) -> bool {
        let Some(inst) = self.panels.get_mut(&panel_id) else {
            return false;
        };
        match &mut inst.state {
            PanelState::FilesDir {
                path_bar,
                status_message,
                status_is_error,
                ..
            }
            | PanelState::FilesCard {
                path_bar,
                status_message,
                status_is_error,
                ..
            } => {
                if matches!(path_bar, PathBarMode::Breadcrumbs) {
                    return false;
                }
                *path_bar = PathBarMode::Breadcrumbs;
                *status_message = None;
                *status_is_error = false;
                true
            }
            _ => false,
        }
    }

    pub fn files_submit_path_bar(&mut self, panel_id: PanelId) -> bool {
        enum SubmitAction {
            None,
            NavigateDir(String),
            OpenFileCard(String, Option<u64>),
            ResolveGoToAsync { request_id: u64, input: String },
            RunOp { origin_path: String, op: FilesOpKind },
        }

        let live = self.store.files.live_mode;
        let action = {
            let Some(inst) = self.panels.get_mut(&panel_id) else {
                return false;
            };
            match &mut inst.state {
                PanelState::FilesDir {
                    dir_path,
                    list,
                    sort,
                    show_hidden,
                    path_bar,
                    status_message,
                    status_is_error,
                    pick_asker_id,
                    is_preview_child,
                    path_bar_seq,
                    ..
                } => match path_bar.clone() {
                    PathBarMode::GoTo { input, .. } => {
                        let Some(norm) = normalize_user_path_input(&input) else {
                            *status_message = Some(format!(
                                "“{}” is not a path — start with ~/ or /",
                                input.trim()
                            ));
                            *status_is_error = true;
                            return true;
                        };
                        if live {
                            // Stat asynchronously before committing so uncached files open as
                            // `files.card` and missing paths show an inline refusal without
                            // clobbering the current directory.
                            *path_bar_seq = path_bar_seq.wrapping_add(1).max(1);
                            *status_message = None;
                            *status_is_error = false;
                            SubmitAction::ResolveGoToAsync {
                                request_id: *path_bar_seq,
                                input: norm,
                            }
                        } else if let Some(parent) = display_parent(&norm)
                            && let Some(listing) = self.store.files.dirs.get(&parent)
                            && let Some(entry) = listing.entries.iter().find(|e| e.path == norm)
                            && !entry.is_dir
                        {
                            *path_bar = PathBarMode::Breadcrumbs;
                            *status_message = None;
                            SubmitAction::OpenFileCard(norm, *pick_asker_id)
                        } else if self.store.files.dirs.contains_key(&norm) {
                            *path_bar = PathBarMode::Breadcrumbs;
                            *status_message = None;
                            SubmitAction::NavigateDir(norm)
                        } else {
                            *status_message = Some(format!("Not found: {norm}"));
                            *status_is_error = true;
                            SubmitAction::None
                        }
                    }
                    PathBarMode::NewDir { input } => match validate_entry_name(&input) {
                        Ok(valid) => {
                            *path_bar = PathBarMode::Breadcrumbs;
                            *status_message = None;
                            SubmitAction::RunOp {
                                origin_path: dir_path.clone(),
                                op: FilesOpKind::MakeDir {
                                    dir: dir_path.clone(),
                                    name: valid.trim().to_string(),
                                },
                            }
                        }
                        Err(err) => {
                            *status_message = Some(err);
                            *status_is_error = true;
                            SubmitAction::None
                        }
                    },
                    PathBarMode::Rename { input, .. } => {
                        let (rows, _) = dir_list_source(
                            dir_path,
                            *sort,
                            *show_hidden,
                            &list.filter_text,
                            *pick_asker_id,
                            &self.store,
                        );
                        let marked: Vec<String> = rows
                            .iter()
                            .filter(|r| list.marks.contains(&r.key))
                            .map(|r| r.key.clone())
                            .collect();
                        let target: Option<String> = if marked.len() == 1 {
                            Some(marked[0].clone())
                        } else if marked.is_empty()
                            && *is_preview_child
                            && !is_display_root(dir_path)
                        {
                            Some(dir_path.clone())
                        } else {
                            None
                        };
                        let Some(target_path) = target else {
                            *path_bar = PathBarMode::Breadcrumbs;
                            return true;
                        };
                        let cur_base = display_basename(&target_path);
                        if input == cur_base || input.trim() == cur_base {
                            *path_bar = PathBarMode::Breadcrumbs;
                            *status_message = None;
                            return true;
                        }
                        match validate_entry_name(&input) {
                            Ok(valid) => {
                                *path_bar = PathBarMode::Breadcrumbs;
                                *status_message = None;
                                SubmitAction::RunOp {
                                    origin_path: dir_path.clone(),
                                    op: FilesOpKind::Rename {
                                        path: target_path,
                                        new_name: valid,
                                    },
                                }
                            }
                            Err(err) => {
                                *status_message = Some(err);
                                *status_is_error = true;
                                SubmitAction::None
                            }
                        }
                    }
                    PathBarMode::ConfirmDelete { paths, .. } => {
                        *path_bar = PathBarMode::Breadcrumbs;
                        *status_message = None;
                        SubmitAction::RunOp {
                            origin_path: dir_path.clone(),
                            op: FilesOpKind::Delete {
                                paths,
                                confirmed_permanent: true,
                            },
                        }
                    }
                    PathBarMode::Breadcrumbs => SubmitAction::None,
                },
                PanelState::FilesCard {
                    path,
                    path_bar,
                    status_message,
                    status_is_error,
                    ..
                } => match path_bar.clone() {
                    PathBarMode::Rename { input, .. } => {
                        let cur_base = display_basename(path);
                        if input == cur_base || input.trim() == cur_base {
                            *path_bar = PathBarMode::Breadcrumbs;
                            *status_message = None;
                            return true;
                        }
                        match validate_entry_name(&input) {
                            Ok(valid) => {
                                *path_bar = PathBarMode::Breadcrumbs;
                                *status_message = None;
                                SubmitAction::RunOp {
                                    origin_path: path.clone(),
                                    op: FilesOpKind::Rename {
                                        path: path.clone(),
                                        new_name: valid,
                                    },
                                }
                            }
                            Err(err) => {
                                *status_message = Some(err);
                                *status_is_error = true;
                                SubmitAction::None
                            }
                        }
                    }
                    PathBarMode::ConfirmDelete { paths, .. } => {
                        *path_bar = PathBarMode::Breadcrumbs;
                        *status_message = None;
                        SubmitAction::RunOp {
                            origin_path: path.clone(),
                            op: FilesOpKind::Delete {
                                paths,
                                confirmed_permanent: true,
                            },
                        }
                    }
                    _ => SubmitAction::None,
                },
                _ => SubmitAction::None,
            }
        };

        match action {
            SubmitAction::None => true,
            SubmitAction::NavigateDir(dir) => self.files_navigate_dir(panel_id, dir),
            SubmitAction::OpenFileCard(file_path, pick_asker_id) => {
                let target = NavTarget::new(
                    "files.card",
                    format_files_card_arg(&file_path, pick_asker_id),
                    display_basename(&file_path),
                );
                self.open_child_from(panel_id, target, false);
                self.sync_files_panels();
                true
            }
            SubmitAction::ResolveGoToAsync { request_id, input } => {
                self.effects.push(Effect::FilesResolveGoTo {
                    panel_id: panel_id.0,
                    request_id,
                    input,
                });
                true
            }
            SubmitAction::RunOp { origin_path, op } => {
                self.effects.push(Effect::FilesRunOp {
                    origin_panel_id: panel_id.0,
                    origin_path,
                    op,
                });
                true
            }
        }
    }

    // -----------------------------------------------------------------------
    // In-App Files Picker Mode & Mail Integration
    // -----------------------------------------------------------------------

    /// Opens `files.dir` joined as a child of `asker_panel_id` in Pick Mode.
    pub fn open_files_picker(&mut self, asker_panel_id: PanelId) -> Option<PanelId> {
        let errand = self.resolve_picker_errand(asker_panel_id)?;
        let start_dir = self.store.files.last_browsed_dir.clone();
        let arg = format_files_dir_arg(&start_dir, Some(asker_panel_id.0));
        let label = format!("{} · Files", errand.verb_label);
        self.open_child_from(
            asker_panel_id,
            NavTarget::new("files.dir", arg, label),
            false,
        );
        let child_id = self.child_panel_of(asker_panel_id).map(|(cid, _)| cid);
        self.sync_files_panels();
        child_id
    }

    /// Delivers the chosen row(s) / file from a Picker panel to its asker panel, then closes
    /// the outermost picker in the chain so focus returns cleanly to the asker.
    pub fn files_pick_choose(&mut self, picker_panel_id: PanelId) -> bool {
        let (asker_id, chosen_paths): (u64, Vec<String>) = {
            let Some(inst) = self.panels.get(&picker_panel_id) else {
                return false;
            };
            match &inst.state {
                PanelState::FilesDir {
                    dir_path,
                    list,
                    sort,
                    show_hidden,
                    pick_asker_id: Some(aid),
                    ..
                } => {
                    let (rows, tags) = dir_list_source(
                        dir_path,
                        *sort,
                        *show_hidden,
                        &list.filter_text,
                        Some(*aid),
                        &self.store,
                    );
                    let targets = list.action_target_keys(&rows, &tags);
                    (*aid, targets)
                }
                PanelState::FilesCard {
                    path,
                    pick_asker_id: Some(aid),
                    ..
                } => (*aid, vec![path.clone()]),
                _ => return false,
            }
        };

        let Some(errand) = self.resolve_picker_errand_for(picker_panel_id, PanelId(asker_id)) else {
            self.set_files_panel_status(
                picker_panel_id,
                "Open this picker from the panel that asked for it".into(),
                true,
            );
            return true;
        };

        if chosen_paths.is_empty() {
            self.set_files_panel_status(picker_panel_id, "Select a file first".into(), true);
            return true;
        }
        if !errand.allow_multiple && chosen_paths.len() > 1 {
            self.set_files_panel_status(
                picker_panel_id,
                "Select a single item for this action".into(),
                true,
            );
            return true;
        }

        // Validate file vs dir and size constraints against cached listings/cards.
        for p in &chosen_paths {
            let entry_opt = display_parent(p)
                .and_then(|par| self.store.files.dirs.get(&par))
                .and_then(|l| l.entries.iter().find(|e| e.path == *p))
                .or_else(|| self.store.files.cards.get(p).and_then(|c| c.entry.as_ref()));
            if let Some(entry) = entry_opt {
                if entry.is_dir && !errand.allow_dirs {
                    self.set_files_panel_status(
                        picker_panel_id,
                        format!("“{}” is a folder — select a file", entry.name),
                        true,
                    );
                    return true;
                }
                if !entry.is_dir && !errand.allow_files {
                    self.set_files_panel_status(
                        picker_panel_id,
                        format!("“{}” is a file — select a folder", entry.name),
                        true,
                    );
                    return true;
                }
                if let Some(max_b) = errand.max_file_bytes
                    && entry.size_bytes > max_b
                {
                    self.set_files_panel_status(
                        picker_panel_id,
                        format!(
                            "“{}” exceeds the {} limit",
                            entry.name,
                            crate::files_model::fmt_file_size(max_b)
                        ),
                        true,
                    );
                    return true;
                }
            } else {
                self.set_files_panel_status(
                    picker_panel_id,
                    "Wait for file metadata to finish loading before choosing".into(),
                    true,
                );
                return true;
            }
        }

        match errand.target {
            PickerTarget::MailDraft { panel_id, draft_id } => {
                self.effects.push(Effect::FilesAttachPathsToDraft {
                    panel_id,
                    draft_id,
                    paths: chosen_paths,
                });
            }
        }

        // Close the outermost picker panel in the chain (closing all child pickers beneath it!).
        let outermost = self.find_outermost_picker(picker_panel_id, asker_id);
        self.close_panel(outermost);
        self.focus_panel(PanelId(asker_id));
        self.sync_files_panels();
        true
    }

    fn find_outermost_picker(&self, start: PanelId, asker_id: u64) -> PanelId {
        let Some((l_idx, side, _)) = self.locate_panel(start) else {
            return start;
        };
        let Some(h) = self.hierarchy_at(l_idx, side) else {
            return start;
        };
        let mut cur = start;
        while let Some(parent) = h.parent_of(cur) {
            let is_same_picker = match self.panels.get(&parent).map(|p| &p.state) {
                Some(PanelState::FilesDir {
                    pick_asker_id: Some(aid),
                    ..
                })
                | Some(PanelState::FilesCard {
                    pick_asker_id: Some(aid),
                    ..
                }) => *aid == asker_id,
                _ => false,
            };
            if is_same_picker {
                cur = parent;
            } else {
                break;
            }
        }
        cur
    }

    /// Attaches files currently held on the Files internal clipboard directly to `draft_panel_id`.
    pub fn files_attach_clipboard_to_draft(&mut self, draft_panel_id: PanelId) -> bool {
        let Some(clip) = self.store.files.clipboard.clone() else {
            return false;
        };
        if clip.paths.is_empty() {
            return false;
        }
        let Some(PanelState::MailDraft {
            draft,
            sent,
            restore_state,
            ..
        }) = self.panels.get(&draft_panel_id).map(|p| &p.state)
        else {
            return false;
        };
        if *sent || *restore_state != crate::apps::DraftRestoreState::Ready {
            return false;
        }
        self.effects.push(Effect::FilesAttachPathsToDraft {
            panel_id: draft_panel_id.0,
            draft_id: draft.id.clone(),
            paths: clip.paths,
        });
        true
    }

    /// Opens a downloaded Mail attachment ONLY under the originating `MailThread` panel that
    /// triggered the download; silently drops late completions if that panel was closed so
    /// focus is never hijacked on an unrelated panel.
    pub fn open_downloaded_attachment_if_origin_live(
        &mut self,
        message_id: &str,
        attachment_id: &str,
        local_path: String,
        meta: FileCardAttachmentMeta,
    ) -> Option<PanelId> {
        let origin = self
            .pending_attachment_panels
            .remove(&(message_id.to_string(), attachment_id.to_string()));
        match origin {
            Some(pid) if self.panels.contains_key(&pid) => {
                Some(self.open_mail_attachment_card(Some(pid), local_path, meta))
            }
            _ => None,
        }
    }

    /// Opens a downloaded Mail attachment in a joined child `files.card` panel (Attachment Mode).
    pub fn open_mail_attachment_card(
        &mut self,
        parent_panel_id: Option<PanelId>,
        local_path: String,
        meta: FileCardAttachmentMeta,
    ) -> PanelId {
        let key_arg = format!("att:{local_path}");
        let label = if meta.filename.is_empty() {
            display_basename(&local_path).to_string()
        } else {
            meta.filename.clone()
        };
        let card_id = if let Some(parent) = parent_panel_id.filter(|p| self.panels.contains_key(p)) {
            self.open_child_from(parent, NavTarget::new("files.card", &key_arg, &label), false);
            self.child_panel_of(parent)
                .map(|(cid, _)| cid)
                .unwrap_or_else(|| self.launch_into_new_locus_id(PanelKey::new("files.card", &key_arg)))
        } else if let Some(fid) = self.focused_panel_id() {
            self.open_child_from(fid, NavTarget::new("files.card", &key_arg, &label), false);
            self.child_panel_of(fid)
                .map(|(cid, _)| cid)
                .unwrap_or_else(|| self.launch_into_new_locus_id(PanelKey::new("files.card", &key_arg)))
        } else {
            self.launch_into_new_locus_id(PanelKey::new("files.card", &key_arg))
        };

        if let Some(inst) = self.panels.get_mut(&card_id)
            && let PanelState::FilesCard {
                attachment,
                loaded_rev,
                ..
            } = &mut inst.state
        {
            *attachment = Some(meta);
            *loaded_rev = 0;
        }
        self.sync_files_panels();
        card_id
    }

    /// Handles external OS files dropped onto a live panel (`mail.draft` attaches; `files.dir` copies).
    pub fn handle_external_files_dropped(
        &mut self,
        target_panel_id: PanelId,
        paths: Vec<String>,
    ) -> bool {
        if paths.is_empty() {
            return false;
        }
        let Some(state) = self.panels.get(&target_panel_id).map(|p| &p.state) else {
            return false;
        };
        match state {
            PanelState::MailDraft {
                draft,
                sent,
                restore_state,
                ..
            } if !*sent && *restore_state == crate::apps::DraftRestoreState::Ready => {
                self.effects.push(Effect::FilesAttachPathsToDraft {
                    panel_id: target_panel_id.0,
                    draft_id: draft.id.clone(),
                    paths,
                });
                true
            }
            PanelState::FilesDir {
                dir_path,
                pick_asker_id: None,
                ..
            } => {
                self.effects.push(Effect::FilesRunOp {
                    origin_panel_id: target_panel_id.0,
                    origin_path: dir_path.clone(),
                    op: FilesOpKind::Copy {
                        sources: paths,
                        dest_dir: dir_path.clone(),
                    },
                });
                true
            }
            _ => false,
        }
    }

    // -----------------------------------------------------------------------
    // Media One-at-a-Time Coordinator & PDF / Viewer Controls
    // -----------------------------------------------------------------------

    /// Updates `fit_mode` (pinch-to-zoom / double-tap toggle) on an image or PDF `files.card`.
    pub fn files_set_fit_mode(
        &mut self,
        panel_id: PanelId,
        next_mode: crate::files_model::ViewerFitMode,
    ) -> bool {
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesCard { fit_mode, .. } = &mut inst.state
        {
            if *fit_mode == next_mode {
                return false;
            }
            *fit_mode = next_mode;
            return true;
        }
        false
    }

    /// Updates a media panel's displayed `position_ms` locally during live drag scrubbing
    /// without emitting a full `FilesMediaControl` effect on every pointer-move tick.
    pub fn files_set_media_position_local(&mut self, panel_id: PanelId, seek_ms: u64) -> bool {
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesCard { position_ms, .. } = &mut inst.state
        {
            if *position_ms == seek_ms {
                return false;
            }
            *position_ms = seek_ms;
            return true;
        }
        false
    }

    pub fn files_toggle_media_play(&mut self, panel_id: PanelId) -> bool {
        let info = {
            let Some(inst) = self.panels.get(&panel_id) else {
                return false;
            };
            let PanelState::FilesCard {
                path,
                playing,
                position_ms,
                ..
            } = &inst.state
            else {
                return false;
            };
            let Some(card) = self.store.files.cards.get(path) else {
                return false;
            };
            let FileViewerContent::Media {
                media_id,
                local_path,
                ..
            } = &card.viewer
            else {
                return false;
            };
            (*media_id, local_path.clone(), !*playing, *position_ms)
        };
        let (media_id, local_path, next_playing, saved_pos_ms) = info;
        if next_playing {
            self.pause_all_files_media(Some(panel_id));
            self.store.files.active_media_panel = Some(panel_id.0);
        } else if self.store.files.active_media_panel == Some(panel_id.0) {
            self.store.files.active_media_panel = None;
        }
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesCard { playing, .. } = &mut inst.state
        {
            *playing = next_playing;
        }
        self.effects.push(Effect::FilesMediaControl {
            panel_id: panel_id.0,
            media_id,
            local_path,
            playing: next_playing,
            seek_ms: (next_playing && saved_pos_ms > 0).then_some(saved_pos_ms),
            release: false,
        });
        true
    }

    pub fn files_seek_media(&mut self, panel_id: PanelId, seek_ms: u64) -> bool {
        let info = {
            let Some(inst) = self.panels.get(&panel_id) else {
                return false;
            };
            let PanelState::FilesCard { path, playing, .. } = &inst.state else {
                return false;
            };
            let Some(card) = self.store.files.cards.get(path) else {
                return false;
            };
            let FileViewerContent::Media {
                media_id,
                local_path,
                ..
            } = &card.viewer
            else {
                return false;
            };
            (*media_id, local_path.clone(), *playing)
        };
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesCard { position_ms, .. } = &mut inst.state
        {
            *position_ms = seek_ms;
        }
        self.effects.push(Effect::FilesMediaControl {
            panel_id: panel_id.0,
            media_id: info.0,
            local_path: info.1,
            playing: info.2,
            seek_ms: Some(seek_ms),
            release: false,
        });
        true
    }

    /// Pauses every currently playing media panel except `except` (strict one-at-a-time rule).
    pub fn pause_all_files_media(&mut self, except: Option<PanelId>) {
        let mut to_pause = Vec::new();
        for (&pid, inst) in &mut self.panels {
            if Some(pid) == except {
                continue;
            }
            if let PanelState::FilesCard { path, playing, .. } = &mut inst.state
                && *playing
            {
                *playing = false;
                if let Some(card) = self.store.files.cards.get(path)
                    && let FileViewerContent::Media {
                        media_id,
                        local_path,
                        ..
                    } = &card.viewer
                {
                    to_pause.push((pid.0, *media_id, local_path.clone()));
                } else {
                    to_pause.push((pid.0, 0, String::new()));
                }
            }
        }
        if let Some(active_raw) = self.store.files.active_media_panel
            && except.map(|p| p.0) != Some(active_raw)
            && !to_pause.iter().any(|(pid, _, _)| *pid == active_raw)
        {
            to_pause.push((active_raw, 0, String::new()));
        }
        if except.is_none()
            || self.store.files.active_media_panel != except.map(|p| p.0)
        {
            self.store.files.active_media_panel = except.map(|p| p.0);
        }
        for (pid, media_id, local_path) in to_pause {
            self.effects.push(Effect::FilesMediaControl {
                panel_id: pid,
                media_id,
                local_path,
                playing: false,
                seek_ms: None,
                release: true,
            });
        }
    }

    /// Pauses and releases the active media session when its panel scrolls completely outside the
    /// visible viewport (preserving `position_ms` so returning and pressing Play resumes seamlessly).
    pub fn pause_files_media_if_panel_offscreen(&mut self, panel_id: PanelId) -> bool {
        if self.store.files.active_media_panel != Some(panel_id.0) {
            return false;
        }
        self.pause_all_files_media(None);
        true
    }

    pub fn apply_files_media_progress(
        &mut self,
        panel_id: PanelId,
        playing: bool,
        position_ms: u64,
        duration_ms: Option<u64>,
        aspect_ratio: Option<(u32, u32)>,
        error: Option<String>,
    ) {
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesCard {
                playing: p,
                position_ms: pos,
                duration_ms: dur,
                aspect_ratio: ar,
                media_error,
                ..
            } = &mut inst.state
        {
            *p = playing;
            *pos = position_ms;
            if duration_ms.is_some() {
                *dur = duration_ms;
            }
            if aspect_ratio.is_some() {
                *ar = aspect_ratio;
            }
            *media_error = error;
        }
        if !playing && self.store.files.active_media_panel == Some(panel_id.0) {
            self.store.files.active_media_panel = None;
        }
    }

    /// Explicitly navigates a PDF viewer to `page` (Next/Prev button or internal PDF link),
    /// bumping `pdf_scroll_seq` so Desktop & Android scroll the viewport to that page.
    pub fn files_set_pdf_page(&mut self, panel_id: PanelId, page: usize) -> bool {
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesCard {
                current_page,
                pdf_scroll_seq,
                ..
            } = &mut inst.state
        {
            *current_page = page;
            *pdf_scroll_seq = pdf_scroll_seq.wrapping_add(1).max(1);
            return true;
        }
        false
    }

    /// Updates `current_page` from passive viewport scroll geometry WITHOUT bumping `pdf_scroll_seq`
    /// so user scrolling never fights programmatic scroll requests.
    pub fn files_sync_pdf_visible_page(&mut self, panel_id: PanelId, page: usize) -> bool {
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesCard { current_page, .. } = &mut inst.state
            && *current_page != page
        {
            *current_page = page;
            return true;
        }
        false
    }

    pub fn files_set_viewer_fit(&mut self, panel_id: PanelId, fit: ViewerFitMode) -> bool {
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesCard { fit_mode, .. } = &mut inst.state
        {
            *fit_mode = fit;
            return true;
        }
        false
    }

    pub fn files_request_pdf_copy(
        &mut self,
        panel_id: PanelId,
        doc_id: u64,
        start_page: usize,
        start_glyph: usize,
        end_page: usize,
        end_glyph: usize,
    ) {
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesCard { copy_progress, .. } = &mut inst.state
        {
            *copy_progress = Some("Copying selection…".into());
        }
        self.effects.push(Effect::FilesPdfCopyText {
            panel_id: panel_id.0,
            doc_id,
            start_page,
            start_glyph,
            end_page,
            end_glyph,
        });
    }

    pub fn apply_files_pdf_copy_finished(&mut self, panel_id: PanelId, error: Option<String>) {
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesCard {
                copy_progress,
                status_message,
                status_is_error,
                ..
            } = &mut inst.state
        {
            *copy_progress = None;
            if let Some(err) = error {
                *status_message = Some(err);
                *status_is_error = true;
            }
        }
    }

    // -----------------------------------------------------------------------
    // FilesEngine Event Ingestion
    // -----------------------------------------------------------------------

    pub fn apply_files_dir_loaded(
        &mut self,
        panel_id: PanelId,
        request_id: u64,
        listing: FilesDirListing,
    ) {
        let matched_in_flight = self
            .store
            .files
            .in_flight_dirs
            .get(&panel_id.0)
            .is_some_and(|(_, _, rid)| *rid == request_id);
        let removed_rev = if matched_in_flight {
            self.store
                .files
                .in_flight_dirs
                .remove(&panel_id.0)
                .map(|(_, r, _)| r)
        } else {
            None
        };
        let Some(inst) = self.panels.get_mut(&panel_id) else {
            self.store.files.in_flight_dirs.remove(&panel_id.0);
            return;
        };
        let PanelState::FilesDir {
            dir_path,
            request_seq,
            loaded_rev,
            ..
        } = &mut inst.state
        else {
            return;
        };
        if *dir_path != listing.dir_path || request_id < *request_seq {
            return;
        }
        let target_rev = removed_rev.unwrap_or_else(|| self.store.files.dir_rev(dir_path));
        *loaded_rev = (*loaded_rev).max(target_rev);
        self.store
            .files
            .dirs
            .insert(listing.dir_path.clone(), listing);
        self.ensure_focused_files_dir_preview();
    }

    /// Ensures a focused Main `files.dir` panel with no child beside it immediately previews its
    /// current cursor row (defaulting to row 0) so focusing a folder with photos/files displays
    /// its preview right away instead of waiting for a cursor movement.
    pub(super) fn ensure_focused_files_dir_preview(&mut self) {
        if self.overview_open || self.is_fullscreen() || self.is_focus_in_sidebar() {
            return;
        }
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        if !matches!(
            self.panels.get(&pid).map(|p| &p.state),
            Some(PanelState::FilesDir { .. })
        ) {
            return;
        }
        if self.main_hierarchy().child_of(pid).is_some() {
            return;
        }
        let target = {
            let store = &self.store;
            let effects = &self.effects;
            let history = &self.history;
            self.panels
                .get(&pid)
                .and_then(|p| p.current_selection_target(store, effects, history))
        };
        if let Some(target) = target {
            self.open_child_from(pid, target, true);
        }
    }

    pub fn apply_files_card_loaded(
        &mut self,
        panel_id: PanelId,
        request_id: u64,
        mut card: FileCardData,
    ) {
        let matched_in_flight = self
            .store
            .files
            .in_flight_cards
            .get(&panel_id.0)
            .is_some_and(|(_, _, rid)| *rid == request_id);
        let removed_rev = if matched_in_flight {
            self.store
                .files
                .in_flight_cards
                .remove(&panel_id.0)
                .map(|(_, r, _)| r)
        } else {
            None
        };
        let Some(inst) = self.panels.get_mut(&panel_id) else {
            // Panel closed while load was in flight — close any newly minted PDF handle right away!
            self.store.files.in_flight_cards.remove(&panel_id.0);
            if let FileViewerContent::Pdf { doc_id, .. } = card.viewer {
                self.effects.push(Effect::FilesClosePdfDoc { doc_id });
            }
            return;
        };
        let PanelState::FilesCard {
            path,
            request_seq,
            loaded_rev,
            fit_mode,
            ..
        } = &mut inst.state
        else {
            if let FileViewerContent::Pdf { doc_id, .. } = card.viewer {
                self.effects.push(Effect::FilesClosePdfDoc { doc_id });
            }
            return;
        };
        if *path != card.display_path || request_id < *request_seq {
            if let FileViewerContent::Pdf { doc_id, .. } = card.viewer {
                self.effects.push(Effect::FilesClosePdfDoc { doc_id });
            }
            return;
        }
        let target_rev = removed_rev.unwrap_or(self.store.files.global_reset_rev);
        *loaded_rev = (*loaded_rev).max(target_rev);

        // Initialize fit_mode default ONLY on first load (don't reset user's chosen zoom on refresh).
        let is_first_load = !self.store.files.cards.contains_key(&card.display_path);
        if is_first_load {
            match &card.viewer {
                FileViewerContent::Pdf { .. } => *fit_mode = ViewerFitMode::FitWidth,
                FileViewerContent::Image { .. } => *fit_mode = ViewerFitMode::FitPage,
                _ => {}
            }
        }
        // Preserve stable `media_id` across metadata-only reloads of the same media file
        // (e.g. macOS iCloud / FileProvider materialization or sync xattr updates) so active
        // playback and drag-to-seek are never interrupted!
        if let Some(prev) = self.store.files.cards.get(&card.display_path)
            && let FileViewerContent::Media {
                media_id: prev_mid,
                local_path: prev_path,
                ..
            } = &prev.viewer
            && let FileViewerContent::Media {
                media_id: ref mut new_mid,
                local_path: ref new_path,
                ..
            } = card.viewer
            && prev_path == new_path
        {
            *new_mid = *prev_mid;
        }
        let new_pdf_id = match card.viewer {
            FileViewerContent::Pdf { doc_id, .. } => Some(doc_id),
            _ => None,
        };
        if let Some(prev) = self
            .store
            .files
            .cards
            .insert(card.display_path.clone(), card)
            && let FileViewerContent::Pdf { doc_id: old_id, .. } = prev.viewer
            && Some(old_id) != new_pdf_id
        {
            self.effects.push(Effect::FilesClosePdfDoc { doc_id: old_id });
        }
    }

    /// Handles a fingerprint-verified unchanged card response so `doc_id` and `media_id`
    /// remain completely stable when an unrelated file changes in the same directory.
    pub fn apply_files_card_unchanged(&mut self, panel_id: PanelId, request_id: u64, card_path: &str) {
        let matched_in_flight = self
            .store
            .files
            .in_flight_cards
            .get(&panel_id.0)
            .is_some_and(|(_, _, rid)| *rid == request_id);
        let removed_rev = if matched_in_flight {
            self.store
                .files
                .in_flight_cards
                .remove(&panel_id.0)
                .map(|(_, r, _)| r)
        } else {
            None
        };
        let Some(inst) = self.panels.get_mut(&panel_id) else {
            self.store.files.in_flight_cards.remove(&panel_id.0);
            return;
        };
        let PanelState::FilesCard {
            path,
            request_seq,
            loaded_rev,
            ..
        } = &mut inst.state
        else {
            return;
        };
        if *path != card_path || request_id < *request_seq {
            return;
        }
        let target_rev = removed_rev.unwrap_or(self.store.files.global_reset_rev);
        *loaded_rev = (*loaded_rev).max(target_rev);
    }

    /// Handles asynchronous `Go to` filesystem stat resolution without clobbering the current
    /// directory on missing/invalid paths.
    pub fn apply_files_goto_resolved(
        &mut self,
        panel_id: PanelId,
        request_id: u64,
        resolution: GoToResolution,
    ) {
        let pick_asker_id = {
            let Some(inst) = self.panels.get_mut(&panel_id) else {
                return;
            };
            let PanelState::FilesDir {
                path_bar,
                status_message,
                status_is_error,
                path_bar_seq,
                pick_asker_id,
                ..
            } = &mut inst.state
            else {
                return;
            };
            if request_id < *path_bar_seq || !matches!(path_bar, PathBarMode::GoTo { .. }) {
                return;
            }
            match &resolution {
                GoToResolution::Directory(_) | GoToResolution::File(_) => {
                    *path_bar = PathBarMode::Breadcrumbs;
                    *status_message = None;
                    *status_is_error = false;
                    *pick_asker_id
                }
                GoToResolution::Error(err) => {
                    *status_message = Some(err.clone());
                    *status_is_error = true;
                    return;
                }
            }
        };

        match resolution {
            GoToResolution::Directory(dir) => {
                self.files_navigate_dir(panel_id, dir);
            }
            GoToResolution::File(file_path) => {
                let target = NavTarget::new(
                    "files.card",
                    format_files_card_arg(&file_path, pick_asker_id),
                    display_basename(&file_path),
                );
                self.open_child_from(panel_id, target, false);
                self.sync_files_panels();
            }
            GoToResolution::Error(_) => {}
        }
    }

    pub fn apply_files_path_completions(
        &mut self,
        panel_id: PanelId,
        request_id: u64,
        input: String,
        items: Vec<PathCompletionItem>,
    ) {
        if let Some(inst) = self.panels.get_mut(&panel_id)
            && let PanelState::FilesDir {
                path_bar:
                    PathBarMode::GoTo {
                        input: cur_input,
                        completions,
                        selected,
                    },
                path_bar_seq,
                ..
            } = &mut inst.state
            && request_id >= *path_bar_seq
            && *cur_input == input
        {
            *completions = items;
            if *selected >= completions.len() {
                *selected = 0;
            }
        }
    }

    pub fn apply_files_run_progress(&mut self, progress: FilesRunProgress) {
        let run_id = progress.run_id;
        let msg = if progress.total > 1 {
            format!(
                "{} {}/{} · {}",
                progress.op_label,
                progress.completed + 1,
                progress.total,
                progress.current_name
            )
        } else {
            format!("{} · {}", progress.op_label, progress.current_name)
        };
        self.store.files.active_run = Some(progress);
        self.global_alerts.retain(|a| {
            !matches!(a.action, GlobalAlertAction::CancelFilesRun { .. })
        });
        self.push_global_alert(
            msg,
            Tone::Strong,
            "Cancel",
            GlobalAlertAction::CancelFilesRun { run_id },
            None,
        );
    }

    pub fn apply_files_run_finished(&mut self, outcome: FilesRunOutcome) {
        self.store.files.active_run = None;
        self.store.files.undo = outcome.undo.clone();
        self.global_alerts.retain(|a| {
            !matches!(a.action, GlobalAlertAction::CancelFilesRun { .. })
        });

        // Remove ONLY completed source paths from Move clipboard so partial failures/cancels
        // preserve remaining items for retry.
        if !outcome.moved_sources.is_empty() {
            if let Some(ref mut clip) = self.store.files.clipboard
                && clip.op == FilesClipboardOp::Move
            {
                clip.paths.retain(|p| !outcome.moved_sources.contains(p));
                if clip.paths.is_empty() {
                    self.store.files.clipboard = None;
                }
            }
        } else if let Some(ref moved_sources) = outcome.clear_clipboard_if_move_of
            && let Some(ref clip) = self.store.files.clipboard
            && clip.op == FilesClipboardOp::Move
            && clip.paths == *moved_sources
        {
            self.store.files.clipboard = None;
        }

        // Prune deleted paths from the Files clipboard.
        if !outcome.deleted_paths.is_empty()
            && let Some(ref mut clip) = self.store.files.clipboard
        {
            clip.paths.retain(|p| !outcome.deleted_paths.contains(p));
            if clip.paths.is_empty() {
                self.store.files.clipboard = None;
            }
        }

        // Retarget originating panel if it performed a rename and is still pointing at the old path.
        if let Some((ref from_path, ref to_path)) = outcome.renamed {
            self.retarget_files_panel_if_on(PanelId(outcome.origin_panel_id), from_path, to_path);
        }

        // Close unparented deleted cards and advance parent list preview on deleted rows.
        if !outcome.deleted_paths.is_empty() {
            let deleted_set: BTreeSet<&str> =
                outcome.deleted_paths.iter().map(String::as_str).collect();
            let origin_pid = PanelId(outcome.origin_panel_id);
            let origin_still_matches = match self.panels.get(&origin_pid).map(|p| &p.state) {
                Some(PanelState::FilesDir { dir_path, .. }) => *dir_path == outcome.origin_path,
                Some(PanelState::FilesCard { path, .. }) => *path == outcome.origin_path,
                _ => false,
            };
            if origin_still_matches {
                if matches!(
                    self.panels.get(&origin_pid).map(|p| &p.state),
                    Some(PanelState::FilesCard { .. })
                ) {
                    self.close_panel(origin_pid);
                } else if let Some(inst) = self.panels.get_mut(&origin_pid)
                    && let PanelState::FilesDir {
                        dir_path,
                        list,
                        sort,
                        show_hidden,
                        pick_asker_id,
                        ..
                    } = &mut inst.state
                {
                    list.marks.retain(|k| !deleted_set.contains(k.as_str()));
                    let dpath = dir_path.clone();
                    let sort_v = *sort;
                    let show_h = *show_hidden;
                    let filter_t = list.filter_text.clone();
                    let asker = *pick_asker_id;
                    let prev_cursor_idx = list.cursor_index;
                    // Prune deleted entries from cached listing and compute next preview row.
                    if let Some(listing) = self.store.files.dirs.get_mut(&dpath) {
                        listing
                            .entries
                            .retain(|e| !deleted_set.contains(e.path.as_str()));
                    }
                    let (rows, _) = dir_list_source(&dpath, sort_v, show_h, &filter_t, asker, &self.store);
                    let next_row = if rows.is_empty() {
                        None
                    } else {
                        let idx = prev_cursor_idx.min(rows.len() - 1);
                        Some((idx, rows[idx].key.clone(), rows[idx].target.clone()))
                    };
                    if let Some(inst) = self.panels.get_mut(&origin_pid)
                        && let PanelState::FilesDir { list, .. } = &mut inst.state
                    {
                        if let Some((idx, ref key, _)) = next_row {
                            list.cursor_index = idx;
                            list.cursor_key = Some(key.clone());
                        } else {
                            list.cursor_index = 0;
                            list.cursor_key = None;
                        }
                    }
                    // If the preview child of `origin_pid` was one of the deleted items, advance it!
                    let deleted_child = self
                        .child_panel_of(origin_pid)
                        .filter(|(cid, _)| match self.panels.get(cid).map(|p| &p.state) {
                            Some(PanelState::FilesCard { path, .. }) => {
                                deleted_set.contains(path.as_str())
                            }
                            Some(PanelState::FilesDir { dir_path, .. }) => {
                                deleted_set.contains(dir_path.as_str())
                            }
                            _ => false,
                        });
                    if let Some((cid, is_prev)) = deleted_child {
                        if is_prev
                            && let Some((_, _, Some(target))) = next_row
                        {
                            self.open_child_from(origin_pid, target, true);
                        } else {
                            self.close_panel(cid);
                        }
                    }
                }
            }
            for p in &outcome.deleted_paths {
                if let Some(old) = self.store.files.cards.remove(p)
                    && let FileViewerContent::Pdf { doc_id, .. } = old.viewer
                {
                    self.effects.push(Effect::FilesClosePdfDoc { doc_id });
                }
            }
        }

        // Surface failures honestly in panel status (if still on origin_path) + Global Alert if needed.
        if !outcome.failed.is_empty() {
            let detail: String = outcome
                .failed
                .iter()
                .take(3)
                .map(|(n, e)| format!("{n}: {e}"))
                .collect::<Vec<_>>()
                .join("; ");
            let msg = if outcome.succeeded > 0 {
                format!(
                    "{}: {} succeeded, {} failed ({detail})",
                    outcome.op_summary,
                    outcome.succeeded,
                    outcome.failed.len()
                )
            } else {
                detail.clone()
            };
            let origin_pid = PanelId(outcome.origin_panel_id);
            let still_origin = match self.panels.get(&origin_pid).map(|p| &p.state) {
                Some(PanelState::FilesDir { dir_path, .. }) => *dir_path == outcome.origin_path,
                Some(PanelState::FilesCard { path, .. }) => *path == outcome.origin_path,
                _ => false,
            };
            if still_origin {
                self.set_files_panel_status(origin_pid, msg.clone(), true);
            } else {
                self.push_global_alert(
                    msg,
                    Tone::Alert,
                    "Effects",
                    GlobalAlertAction::OpenEffects {
                        focus_effect_id: None,
                    },
                    None,
                );
            }
        } else if outcome.cancelled {
            let msg = format!(
                "Cancelled {} ({} completed)",
                outcome.op_summary, outcome.succeeded
            );
            self.set_files_panel_status(PanelId(outcome.origin_panel_id), msg, false);
        }

        self.sync_files_panels();
    }

    pub fn apply_files_undo_outcome(
        &mut self,
        origin_panel_id: PanelId,
        summary: String,
        errors: Vec<String>,
        renamed: Option<(String, String)>,
        undo: FilesUndoState,
    ) {
        self.store.files.undo = undo;
        if let Some((from_path, to_path)) = renamed {
            self.retarget_files_panel_if_on(origin_panel_id, &from_path, &to_path);
        }
        if !errors.is_empty() {
            let msg = format!("Undo partial/refused: {}", errors.join("; "));
            self.set_files_panel_status(origin_panel_id, msg, true);
        } else {
            self.set_files_panel_status(origin_panel_id, summary, false);
        }
        self.sync_files_panels();
    }

    pub fn apply_files_dirs_changed(&mut self, display_dirs: Vec<String>, write_counter: u64) {
        let next_rev = self
            .store
            .files
            .write_counter
            .max(write_counter)
            .max(self.store.files.write_counter.wrapping_add(1).max(1));
        self.store.files.write_counter = next_rev;
        if display_dirs.is_empty() {
            self.store.files.global_reset_rev = next_rev;
        } else {
            for d in &display_dirs {
                self.store.files.dir_revisions.insert(d.clone(), next_rev);
            }
        }
        self.sync_files_panels();
    }

    pub fn apply_files_agent_mutated(
        &mut self,
        renamed: Option<(String, String)>,
        trashed: Option<String>,
        touched_dirs: Vec<String>,
        write_counter: u64,
    ) {
        if let Some((from_path, to_path)) = renamed {
            let pids: Vec<PanelId> = self.panels.keys().copied().collect();
            for pid in pids {
                self.retarget_files_panel_if_on(pid, &from_path, &to_path);
            }
        }
        if let Some(trashed_path) = trashed {
            self.store.files.cards.remove(&trashed_path);
            let closing: Vec<PanelId> = self
                .panels
                .iter()
                .filter_map(|(&pid, inst)| match &inst.state {
                    PanelState::FilesCard { path, .. } if *path == trashed_path => Some(pid),
                    PanelState::FilesDir { dir_path, .. } if *dir_path == trashed_path => Some(pid),
                    _ => None,
                })
                .collect();
            for pid in closing {
                self.close_panel(pid);
            }
        }
        self.apply_files_dirs_changed(touched_dirs, write_counter);
    }

    fn retarget_files_panel_if_on(&mut self, panel_id: PanelId, from_path: &str, to_path: &str) {
        let mut retargeted_card = false;
        if let Some(inst) = self.panels.get_mut(&panel_id) {
            match &mut inst.state {
                PanelState::FilesCard {
                    path,
                    pick_asker_id,
                    loaded_rev,
                    ..
                } if *path == from_path => {
                    *path = to_path.to_string();
                    inst.key = PanelKey::new(
                        "files.card",
                        format_files_card_arg(to_path, *pick_asker_id),
                    );
                    *loaded_rev = 0;
                    retargeted_card = true;
                }
                PanelState::FilesDir {
                    dir_path,
                    pick_asker_id,
                    loaded_rev,
                    ..
                } if *dir_path == from_path => {
                    *dir_path = to_path.to_string();
                    inst.key = PanelKey::new(
                        "files.dir",
                        format_files_dir_arg(to_path, *pick_asker_id),
                    );
                    *loaded_rev = 0;
                    self.store.files.in_flight_dirs.remove(&panel_id.0);
                }
                _ => {}
            }
        }
        if retargeted_card {
            self.store.files.in_flight_cards.remove(&panel_id.0);
            self.maybe_release_unreferenced_card(from_path);
        }
    }

    fn set_files_panel_status(&mut self, panel_id: PanelId, message: String, is_error: bool) {
        if let Some(inst) = self.panels.get_mut(&panel_id) {
            match &mut inst.state {
                PanelState::FilesDir {
                    status_message,
                    status_is_error,
                    ..
                }
                | PanelState::FilesCard {
                    status_message,
                    status_is_error,
                    ..
                } => {
                    *status_message = Some(message);
                    *status_is_error = is_error;
                }
                _ => {}
            }
        }
    }

    /// Extra Markdown provenance snapshot for `files.dir` / `files.card` Panel Context pills.
    pub(super) fn files_context_snapshot(&self, panel_id: PanelId) -> Option<String> {
        let inst = self.panels.get(&panel_id)?;
        match &inst.state {
            PanelState::FilesDir {
                dir_path,
                list,
                sort,
                show_hidden,
                ..
            } => {
                let mut out = String::from("### Files Directory State\n");
                out.push_str(&format!("- Path: `{dir_path}`\n"));
                if let Some(listing) = self.store.files.dirs.get(dir_path) {
                    out.push_str(&format!("- Real path: `{}`\n", listing.real_path));
                    out.push_str(&format!("- Total entries: {}\n", listing.entries.len()));
                    let sample: Vec<String> = listing
                        .entries
                        .iter()
                        .filter(|e| *show_hidden || !e.hidden)
                        .take(30)
                        .map(|e| e.display_name())
                        .collect();
                    if !sample.is_empty() {
                        out.push_str(&format!("- Visible sample: {}\n", sample.join(", ")));
                    }
                }
                out.push_str(&format!("- Sort: {}\n", sort.label()));
                if !list.filter_text.trim().is_empty() {
                    out.push_str(&format!("- Filter: `{}`\n", list.filter_text));
                }
                if !list.marks.is_empty() {
                    let marked: Vec<&str> = list.marks.iter().map(String::as_str).collect();
                    out.push_str(&format!("- Marked paths ({}): {}\n", marked.len(), marked.join(", ")));
                }
                if let Some(ref clip) = self.store.files.clipboard {
                    out.push_str(&format!(
                        "- Files clipboard ({:?}): {}\n",
                        clip.op,
                        clip.paths.join(", ")
                    ));
                }
                Some(out)
            }
            PanelState::FilesCard {
                path,
                attachment,
                current_page,
                ..
            } => {
                let mut out = String::from("### File Card State\n");
                out.push_str(&format!("- Path: `{path}`\n"));
                if let Some(att) = attachment {
                    out.push_str(&format!(
                        "- Mail attachment: `{}` ({}, {} bytes)\n",
                        att.filename, att.mime_type, att.size_bytes
                    ));
                }
                if let Some(card) = self.store.files.cards.get(path) {
                    out.push_str(&format!("- Real path: `{}`\n", card.real_path));
                    out.push_str(&format!("- MIME: `{}`\n", card.mime_type));
                    if let Some(ref e) = card.entry {
                        out.push_str(&format!(
                            "- Size: {} ({} bytes), Modified: {}\n",
                            crate::files_model::fmt_file_size(e.size_bytes),
                            e.size_bytes,
                            e.modified_label
                        ));
                        if let Some(ref target) = e.symlink_target {
                            out.push_str(&format!("- Symlink target: `{target}`\n"));
                        }
                    }
                    match &card.viewer {
                        FileViewerContent::Pdf { page_count, .. } => {
                            out.push_str(&format!(
                                "- PDF: {} pages (viewing page {})\n",
                                page_count,
                                current_page + 1
                            ));
                        }
                        FileViewerContent::Image {
                            pixel_width,
                            pixel_height,
                            ..
                        } => {
                            out.push_str(&format!("- Image: {pixel_width}×{pixel_height} px\n"));
                        }
                        FileViewerContent::Text { content, .. } => {
                            let excerpt: String = content.chars().take(600).collect();
                            out.push_str(&format!("- Text excerpt:\n```\n{excerpt}\n```\n"));
                        }
                        FileViewerContent::Archive {
                            format_label,
                            total_entries,
                            ..
                        } => {
                            out.push_str(&format!(
                                "- {format_label}: {total_entries} entries\n"
                            ));
                        }
                        _ => {}
                    }
                }
                Some(out)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Brick;

    #[test]
    fn files_picker_mode_walks_subdirs_delivers_attachments_and_closes_outermost() {
        let mut s = ShellState::demo();
        s.store.mail_live_mode = true;
        s.launch_into_new_locus(PanelKey::new("mail.draft", "new"));
        let draft_id = s.focused_panel_id().unwrap();

        // Trigger Attach -> opens in-app Files Picker joined to draft
        s.run_panel_action(draft_id, "draft.attach");
        let picker1 = s.focused_panel_id().unwrap();
        assert_ne!(picker1, draft_id);
        assert_eq!(s.panels[&picker1].key.kind, "files.dir");
        assert!(s.panels[&picker1].key.arg.starts_with(&format!("pick:{}:", draft_id.0)));

        // Picker hides write actions like New dir / Delete
        let v1 = s.panel_view(picker1).unwrap();
        assert!(v1.actions.iter().any(|a| a.id == "files.pick_choose"));
        assert!(!v1.actions.iter().any(|a| a.id == "files.new_dir"));
        assert!(!v1.actions.iter().any(|a| a.id == "files.delete"));

        // Walk into Downloads (stays in Pick Mode!)
        s.open_child_from(
            picker1,
            NavTarget::new("files.dir", format_files_dir_arg("~/Downloads", Some(draft_id.0)), "Downloads"),
            false,
        );
        let picker2 = s.focused_panel_id().unwrap();
        s.sync_files_panels();

        // Select report.pdf and choose
        s.toggle_listview_mark_key(picker2, "~/Downloads/report.pdf");
        s.run_panel_action(picker2, "files.pick_choose");

        // Emitted FilesAttachPathsToDraft, closed BOTH pickers, returned focus to draft!
        assert!(s.effects.recorded().iter().any(|e| matches!(
            e,
            Effect::FilesAttachPathsToDraft { panel_id, paths, .. }
            if *panel_id == draft_id.0 && paths == &vec!["~/Downloads/report.pdf".to_string()]
        )));
        assert!(!s.panels.contains_key(&picker1));
        assert!(!s.panels.contains_key(&picker2));
        assert_eq!(s.focused_panel_id(), Some(draft_id));
    }

    #[test]
    fn files_dir_sort_hidden_clipboard_android_confirm_and_media_one_at_a_time() {
        let mut s = ShellState::demo();
        s.launch_into_new_locus(PanelKey::new("files.dir", "~"));
        let dir_pid = s.focused_panel_id().unwrap();

        // Hidden dotfiles excluded by default; shown on toggle
        let count_hidden_off = match &s.panel_view(dir_pid).unwrap().document.bricks[2] {
            Brick::ListView(lv) => lv.rows.len(),
            _ => panic!("expected ListView"),
        };
        s.run_panel_action(dir_pid, "files.toggle_hidden");
        let count_hidden_on = match &s.panel_view(dir_pid).unwrap().document.bricks[2] {
            Brick::ListView(lv) => lv.rows.len(),
            _ => panic!("expected ListView"),
        };
        assert_eq!(count_hidden_on, count_hidden_off + 1);

        // Android no-trash delete opens ConfirmDelete banner instead of immediate FilesRunOp
        s.store.files.undo.trash_supported = false;
        s.toggle_listview_mark_key(dir_pid, "~/notes.txt");
        s.run_panel_action(dir_pid, "files.delete");
        assert!(!s.effects.recorded().iter().any(|e| matches!(e, Effect::FilesRunOp { .. })));
        s.files_submit_path_bar(dir_pid);
        assert!(s.effects.recorded().iter().any(|e| matches!(
            e,
            Effect::FilesRunOp {
                op: FilesOpKind::Delete { confirmed_permanent: true, .. },
                ..
            }
        )));

        // External drag-and-drop onto files.dir queues a Copy run
        s.handle_external_files_dropped(dir_pid, vec!["/tmp/dropped.png".into()]);
        assert!(s.effects.recorded().iter().any(|e| matches!(
            e,
            Effect::FilesRunOp {
                op: FilesOpKind::Copy { sources, dest_dir },
                ..
            } if sources == &vec!["/tmp/dropped.png".to_string()] && dest_dir == "~"
        )));
    }

    #[test]
    fn opaque_paths_preserve_spaces_inner_tilde_and_office_locks_while_goto_supports_emacs_restart() {
        // Opaque paths preserve trailing spaces, literal inner `~`, and `~$` lock names.
        assert_eq!(
            normalize_opaque_display_path("~/report.txt ").as_deref(),
            Some("~/report.txt ")
        );
        assert_eq!(
            normalize_opaque_display_path("~/proj/~/Documents").as_deref(),
            Some("~/proj/~/Documents")
        );
        assert_eq!(
            normalize_opaque_display_path("/tmp/cache/~/.zshrc").as_deref(),
            Some("/tmp/cache/~/.zshrc")
        );
        assert_eq!(
            normalize_opaque_display_path("~/Docs/~$Report.docx").as_deref(),
            Some("~/Docs/~$Report.docx")
        );
        assert_eq!(normalize_opaque_display_path("~/../etc/passwd"), None);
        assert!(is_display_root("~/"));
        assert!(is_display_root("/foo/.."));
        assert!(!is_display_root("/tmp/~/"));

        // GoTo user-typed input applies trim + Emacs `//` and `/~` restart.
        assert_eq!(
            normalize_user_path_input("  ~/Downloads//tmp/work ").as_deref(),
            Some("/tmp/work")
        );
        assert_eq!(
            normalize_user_path_input("~/Downloads/~").as_deref(),
            Some("~")
        );
        // Entry names trim accidental outer spaces.
        assert_eq!(validate_entry_name("  draft.txt  ").unwrap(), "draft.txt");
    }

    #[test]
    fn per_dir_revisions_prevent_reload_storms_and_in_flight_dedup_prevents_stomping() {
        let mut s = ShellState::demo();
        s.set_files_live_mode(true, true, true);
        s.launch_into_new_locus(PanelKey::new("files.dir", "~/Documents"));
        let docs_pid = s.focused_panel_id().unwrap();
        s.launch_into_new_locus(PanelKey::new("files.dir", "~/Downloads"));
        let dl_pid = s.focused_panel_id().unwrap();
        let _ = s.effects.drain_pending_with_ids();

        // Calling sync_files_panels again while requests are in flight must NOT re-emit!
        s.sync_files_panels();
        assert!(s.effects.drain_pending_with_ids().is_empty());

        // Hydrate both dirs cleanly.
        s.apply_files_dir_loaded(
            docs_pid,
            1,
            FilesDirListing {
                dir_path: "~/Documents".into(),
                real_path: "/Users/demo/Documents".into(),
                entries: Vec::new(),
                loading: false,
                error: None,
                storage_permission_required: false,
                revision: 1,
            },
        );
        s.apply_files_dir_loaded(
            dl_pid,
            1,
            FilesDirListing {
                dir_path: "~/Downloads".into(),
                real_path: "/Users/demo/Downloads".into(),
                entries: Vec::new(),
                loading: false,
                error: None,
                storage_permission_required: false,
                revision: 1,
            },
        );

        // External write in ~/Downloads must ONLY reload ~/Downloads, NEVER ~/Documents!
        s.apply_files_dirs_changed(vec!["~/Downloads".into()], 2);
        let pending = s.effects.drain_pending_with_ids();
        assert!(pending.iter().any(|(_, e)| matches!(e, Effect::FilesListDir { dir, .. } if dir == "~/Downloads")));
        assert!(!pending.iter().any(|(_, e)| matches!(e, Effect::FilesListDir { dir, .. } if dir == "~/Documents")));
    }

    #[test]
    fn media_pauses_across_all_locus_switches_resumes_at_position_and_releases_on_close() {
        let mut s = ShellState::demo();
        s.store.files.cards.insert(
            "~/clip.mp4".into(),
            FileCardData {
                display_path: "~/clip.mp4".into(),
                real_path: "/Users/demo/clip.mp4".into(),
                entry: None,
                mime_type: "video/mp4".into(),
                is_markdown: false,
                markdown_rich: None,
                viewer: FileViewerContent::Media {
                    media_id: 42,
                    local_path: "/Users/demo/clip.mp4".into(),
                    kind: crate::files_model::MediaKind::Video,
                    aspect_ratio: Some((16, 9)),
                    playing: false,
                    position_ms: 0,
                    duration_ms: Some(120_000),
                    error: None,
                },
                revision: 1,
                fingerprint: None,
            },
        );
        s.launch_into_new_locus(PanelKey::new("files.card", "~/clip.mp4"));
        let media_pid = s.focused_panel_id().unwrap();
        s.files_toggle_media_play(media_pid);
        s.apply_files_media_progress(media_pid, true, 15_000, Some(120_000), Some((16, 9)), None);
        let _ = s.effects.drain_pending_with_ids();

        // Launching a brand-new Locus must pause AND release hidden media (preserving position_ms)!
        s.launch_into_new_locus(PanelKey::new("files.dir", "~"));
        let paused_effs = s.effects.drain_pending_with_ids();
        assert!(paused_effs.iter().any(|(_, e)| matches!(
            e,
            Effect::FilesMediaControl { panel_id, playing: false, release: true, .. }
            if *panel_id == media_pid.0
        )));

        // Refocusing media panel and pressing Play resumes with saved `seek_ms: Some(15_000)`!
        s.focus_panel(media_pid);
        let _ = s.effects.drain_pending_with_ids();
        s.files_toggle_media_play(media_pid);
        let resume_effs = s.effects.drain_pending_with_ids();
        assert!(resume_effs.iter().any(|(_, e)| matches!(
            e,
            Effect::FilesMediaControl { panel_id, playing: true, seek_ms: Some(15_000), .. }
            if *panel_id == media_pid.0
        )));

        // Closing the media panel emits `release: true`!
        let _ = s.effects.drain_pending_with_ids();
        s.close_panel(media_pid);
        let close_effs = s.effects.drain_pending_with_ids();
        assert!(close_effs.iter().any(|(_, e)| matches!(
            e,
            Effect::FilesMediaControl { panel_id, playing: false, release: true, .. }
            if *panel_id == media_pid.0
        )));
    }

    #[test]
    fn attachment_origin_tracking_drops_closed_origin_and_detached_picker_is_rejected() {
        let mut s = ShellState::demo();
        s.store.mail_live_mode = true;
        s.launch_into_new_locus(PanelKey::new("mail.draft", "new"));
        let draft_id = s.focused_panel_id().unwrap();
        s.run_panel_action(draft_id, "draft.attach");
        let picker_id = s.focused_panel_id().unwrap();

        // Detach picker to its own Locus -> ancestry check must refuse choosing!
        assert!(s.relocate_panel(picker_id, crate::state::DropDestination::NewLocus));
        s.sync_files_panels();
        let _ = s.effects.drain_pending_with_ids();
        s.toggle_listview_mark_key(picker_id, "~/notes.txt");
        s.files_pick_choose(picker_id);
        assert!(
            !s.effects
                .drain_pending_with_ids()
                .iter()
                .any(|(_, e)| matches!(e, Effect::FilesAttachPathsToDraft { .. })),
            "detached picker must NOT attach files to its old draft"
        );

        // Attachment download origin tracking: closing origin panel drops late AttachmentReady.
        let origin_pid = s.focused_panel_id().unwrap();
        s.pending_attachment_panels
            .insert(("msg-1".into(), "att-1".into()), origin_pid);
        s.close_panel(origin_pid);
        let opened = s.open_downloaded_attachment_if_origin_live(
            "msg-1",
            "att-1",
            "/tmp/report.pdf".into(),
            FileCardAttachmentMeta {
                filename: "report.pdf".into(),
                mime_type: "application/pdf".into(),
                size_bytes: 1024,
                message_id: Some("msg-1".into()),
                draft_id: None,
            },
        );
        assert!(opened.is_none(), "closed origin must drop late AttachmentReady");
    }

    #[test]
    fn date_validation_rejects_impossible_dates_and_negated_size_excludes_dirs() {
        let mut s = ShellState::demo();
        s.launch_into_new_locus(PanelKey::new("files.dir", "~"));
        let dir_pid = s.focused_panel_id().unwrap();

        // Invalid Gregorian date 31.02.2026 must report a filter error once committed.
        s.set_list_filter_text(dir_pid, "@modified>=31.02.2026".into());
        s.blur_list_filter(dir_pid);
        let v = s.panel_view(dir_pid).unwrap();
        let lv = match &v.document.bricks[2] {
            Brick::ListView(lv) => lv,
            _ => panic!("expected ListView"),
        };
        assert!(!lv.filter_errors.is_empty(), "31.02.2026 must fail date validation");

        // `@not:size>1kb` must NOT include directories (which have no numeric size tag).
        s.set_list_filter_text(dir_pid, "@not:size>1kb".into());
        s.blur_list_filter(dir_pid);
        let v2 = s.panel_view(dir_pid).unwrap();
        let lv2 = match &v2.document.bricks[2] {
            Brick::ListView(lv) => lv,
            _ => panic!("expected ListView"),
        };
        assert!(
            lv2.rows.iter().all(|r| !r.title.ends_with('/')),
            "directories must not match `@not:size>1kb`"
        );
    }

    #[test]
    fn goto_completion_typing_never_wedges_pending_dir_load_or_in_flight_map() {
        let mut s = ShellState::demo();
        s.set_files_live_mode(true, true, true);
        s.launch_into_new_locus(PanelKey::new("files.dir", "~"));
        let dir_pid = s.focused_panel_id().unwrap();
        s.sync_files_panels();
        let effs = s.effects.drain_pending_with_ids();
        let load_req_id = effs
            .iter()
            .find_map(|(_, e)| match e {
                Effect::FilesListDir {
                    panel_id,
                    request_id,
                    ..
                } if *panel_id == dir_pid.0 => Some(*request_id),
                _ => None,
            })
            .expect("expected pending FilesListDir");
        assert!(s.store.files.in_flight_dirs.contains_key(&dir_pid.0));

        // Open GoTo and type completions WHILE the initial directory load is still in flight!
        s.run_panel_action(dir_pid, "files.goto");
        s.files_set_path_bar_input(dir_pid, "~/Doc".into());
        s.files_set_path_bar_input(dir_pid, "~/Documents".into());
        s.files_cancel_path_bar(dir_pid);

        // Now the original FilesDirLoaded arrives — MUST NOT be rejected as stale, and MUST clear in_flight_dirs!
        s.apply_files_dir_loaded(
            dir_pid,
            load_req_id,
            FilesDirListing {
                dir_path: "~".into(),
                real_path: "/Users/demo".into(),
                entries: vec![],
                loading: false,
                error: None,
                storage_permission_required: false,
                revision: 1,
            },
        );
        assert!(
            !s.store.files.in_flight_dirs.contains_key(&dir_pid.0),
            "in_flight_dirs must clear cleanly after GoTo typing"
        );
        assert!(
            s.store.files.dirs.contains_key("~"),
            "initial dir listing must be accepted despite concurrent GoTo typing"
        );
    }

    #[test]
    fn focusing_files_dir_immediately_previews_first_item_without_cascading() {
        use crate::files_model::{FileEntry, FileKind};

        let mut s = ShellState::demo();
        s.set_files_live_mode(true, true, true);
        s.launch_into_new_locus(PanelKey::new("files.dir", "~"));
        let home_pid = s.focused_panel_id().unwrap();
        let _ = s.effects.drain_pending_with_ids();

        // When ~ finishes loading with a Photos subfolder first, focusing ~ immediately opens
        // Photos/ as a preview child — without opening a grandchild yet!
        s.apply_files_dir_loaded(
            home_pid,
            1,
            FilesDirListing {
                dir_path: "~".into(),
                real_path: "/Users/demo".into(),
                entries: vec![FileEntry {
                    name: "Photos".into(),
                    path: "~/Photos".into(),
                    is_dir: true,
                    is_symlink: false,
                    symlink_target: None,
                    broken_symlink: false,
                    size_bytes: 0,
                    modified_secs: 0,
                    modified_label: "—".into(),
                    modified_ymd: 0,
                    kind: FileKind::Directory,
                    hidden: false,
                    read_only: false,
                }],
                loading: false,
                error: None,
                storage_permission_required: false,
                revision: 1,
            },
        );
        let (photos_pid, is_preview) = s
            .main_hierarchy()
            .child_of(home_pid)
            .expect("focused dir should auto-preview row 0");
        assert!(is_preview, "auto-opened child must be a preview");
        assert_eq!(s.focused_panel_id(), Some(home_pid));

        // Loading the previewed Photos/ folder must NOT cascade a grandchild while it is only a preview.
        s.apply_files_dir_loaded(
            photos_pid,
            1,
            FilesDirListing {
                dir_path: "~/Photos".into(),
                real_path: "/Users/demo/Photos".into(),
                entries: vec![FileEntry {
                    name: "sunset.jpg".into(),
                    path: "~/Photos/sunset.jpg".into(),
                    is_dir: false,
                    is_symlink: false,
                    symlink_target: None,
                    broken_symlink: false,
                    size_bytes: 2048,
                    modified_secs: 0,
                    modified_label: "—".into(),
                    modified_ymd: 0,
                    kind: FileKind::Image,
                    hidden: false,
                    read_only: false,
                }],
                loading: false,
                error: None,
                storage_permission_required: false,
                revision: 1,
            },
        );
        assert!(
            s.main_hierarchy().child_of(photos_pid).is_none(),
            "previewed subfolder must not cascade its own preview until focused"
        );

        // Focusing Photos/ (Right arrow) must IMMEDIATELY preview sunset.jpg without moving cursor!
        s.focus_right();
        assert_eq!(s.focused_panel_id(), Some(photos_pid));
        let (photo_pid, photo_is_preview) = s
            .main_hierarchy()
            .child_of(photos_pid)
            .expect("focusing Photos/ must immediately preview sunset.jpg");
        assert!(photo_is_preview);
        assert_eq!(
            s.panels.get(&photo_pid).map(|p| p.key.arg.as_str()),
            Some("~/Photos/sunset.jpg")
        );

        // Closing the preview explicitly keeps it closed until user navigates/refocuses.
        s.close_panel(photo_pid);
        assert!(s.main_hierarchy().child_of(photos_pid).is_none());
    }
}
