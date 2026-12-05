//! Live Mail runtime integration, form field mutations, collapsible thread/quote toggles,
//! 10-second Undo-Send Global Alert countdowns, `mailto:` intake, and server draft autosave.

use crate::apps::PanelState;
use crate::effects::Effect;
use crate::mail_model::{
    DraftLifecycle, MailDraftRecord, MailFolder, MailHydration, MailThreadRecord, MailtoPayload,
    QuotedRichContent,
};
use crate::panel::{PanelId, PanelKey};
use crate::ui::{AttachmentChip, DocBlock, InlineSpan, NavTarget, Tone};

use super::{GlobalAlertAction, ShellState};

/// Smart preview dwell duration (in logical ms) before an unread thread auto-marks read.
pub const AUTO_READ_DWELL_MS: u64 = 650;
/// Debounce window (in logical ms) before dirty drafts autosave to the server.
pub const DRAFT_AUTOSAVE_DEBOUNCE_MS: u64 = 1500;

impl ShellState {
    pub fn note_draft_edited(&mut self, now_ms: u64) {
        self.last_draft_edit_ms = Some(now_ms);
    }

    pub fn next_draft_autosave_deadline_ms(&self) -> Option<u64> {
        if !self.has_dirty_live_drafts() {
            return None;
        }
        self.last_draft_edit_ms
            .map(|t| t.saturating_add(DRAFT_AUTOSAVE_DEBOUNCE_MS))
    }

    pub fn tick_draft_autosave(&mut self, now_ms: u64) -> usize {
        if !self.has_dirty_live_drafts() {
            self.last_draft_edit_ms = None;
            return 0;
        }
        let Some(edited_ms) = self.last_draft_edit_ms else {
            return 0;
        };
        if now_ms.saturating_sub(edited_ms) < DRAFT_AUTOSAVE_DEBOUNCE_MS {
            return 0;
        }
        let count = self.enqueue_dirty_draft_autosaves();
        if count > 0 {
            self.last_draft_edit_ms = None;
        }
        count
    }
    pub fn set_panel_form_field(
        &mut self,
        panel_id: PanelId,
        field_id: &str,
        value: String,
    ) -> bool {
        if self.locate_panel(panel_id).is_none() {
            return false;
        }
        if self.focused_panel_id() != Some(panel_id) {
            self.focus_panel(panel_id);
        }
        let changed = self
            .panels
            .get_mut(&panel_id)
            .is_some_and(|p| p.set_form_field(field_id, value));
        if changed
            && let Some(PanelState::CalendarDraft { draft, .. }) =
                self.panels.get(&panel_id).map(|p| &p.state)
        {
            crate::apps::calendar::upsert_store_draft(&mut self.store, draft);
        }
        changed
    }

    pub fn select_panel_form_option(
        &mut self,
        panel_id: PanelId,
        field_id: &str,
        value: &str,
    ) -> bool {
        if self.locate_panel(panel_id).is_none() {
            return false;
        }
        if self.focused_panel_id() != Some(panel_id) {
            self.focus_panel(panel_id);
        }
        let store = &self.store;
        let (changed, orphan_effect) = self
            .panels
            .get_mut(&panel_id)
            .map(|p| p.select_form_option(field_id, value, store))
            .unwrap_or((false, None));
        if changed
            && let Some(PanelState::CalendarDraft { draft, .. }) =
                self.panels.get(&panel_id).map(|p| &p.state)
        {
            crate::apps::calendar::upsert_store_draft(&mut self.store, draft);
        }
        if let Some(eff) = orphan_effect {
            self.effects.push(eff);
        }
        changed
    }

    pub fn remove_draft_attachment(&mut self, panel_id: PanelId, attachment_id: &str) -> bool {
        self.panels
            .get_mut(&panel_id)
            .is_some_and(|p| p.remove_draft_attachment(attachment_id))
    }

    pub fn add_draft_attachment(
        &mut self,
        panel_id: Option<PanelId>,
        draft_id: &str,
        chip: AttachmentChip,
    ) -> bool {
        if let Some(pid) = panel_id
            && let Some(p) = self.panels.get_mut(&pid)
            && p.add_draft_attachment(chip.clone())
        {
            return true;
        }
        for p in self.panels.values_mut() {
            if let PanelState::MailDraft { draft, .. } = &p.state
                && draft.id == draft_id
            {
                return p.add_draft_attachment(chip);
            }
        }
        false
    }

    pub fn toggle_thread_message(&mut self, panel_id: PanelId, message_id: &str) -> bool {
        let default_open = self
            .panels
            .get(&panel_id)
            .and_then(|p| match &p.state {
                PanelState::MailThread { thread_id, .. } => Some(thread_id.as_str()),
                _ => None,
            })
            .and_then(|tid| self.store.mail.threads.iter().find(|t| t.id == tid))
            .map(|t| {
                let total = t.messages.len();
                t.messages
                    .iter()
                    .enumerate()
                    .find(|(_, m)| m.id == message_id)
                    .is_some_and(|(idx, m)| idx + 1 == total || m.unread)
            })
            .unwrap_or(true);
        self.panels
            .get_mut(&panel_id)
            .is_some_and(|p| p.toggle_feed_entry(message_id, default_open))
    }

    pub fn toggle_thread_quote(&mut self, panel_id: PanelId, quote_key: &str) -> bool {
        self.panels
            .get_mut(&panel_id)
            .is_some_and(|p| p.toggle_rich_quote(quote_key))
    }

    pub fn open_external_url(&mut self, url: String) {
        if url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            || url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        {
            self.effects.push(Effect::OpenUrl { url });
        } else if url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:")) {
            let payload = parse_mailto_in_core(&url);
            self.open_mailto_draft(payload);
        }
    }

    /// Opens either an internal Superapp panel link (`superapp://panel/<kind>/<arg>` /
    /// `panel://<kind>/<arg>`) or an external `http(s)` / `mailto:` URL clicked inside
    /// `source_panel_id`.
    ///
    /// For panel links:
    /// - Strictly ignored if clicked inside an untrusted mail panel (`MailThread` / `MailDraft`).
    /// - If the target panel is ALREADY open anywhere (current locus, sidebar, or another locus),
    ///   moves focus directly to it (never opens a duplicate).
    /// - Otherwise opens it as a focused child beside `source_panel_id` (or in a new locus if
    ///   `source_panel_id` is absent).
    ///
    /// Returns `true` when workspace focus/navigation changed (so UI shells can animate the camera).
    pub fn open_link_from_panel(
        &mut self,
        source_panel_id: Option<PanelId>,
        url: String,
    ) -> bool {
        if let Some((kind, arg)) = crate::panel::parse_superapp_panel_link(&url) {
            if let Some(src_pid) = source_panel_id
                && matches!(
                    self.panels.get(&src_pid).map(|p| &p.state),
                    Some(PanelState::MailThread { .. } | PanelState::MailDraft { .. })
                )
            {
                return false;
            }
            let key = PanelKey::new(&kind, &arg);
            if let Some(existing) = self.find_existing_by_key(&key) {
                self.focus_panel(existing.panel_id);
                return true;
            }
            let label = self.make_pill_ref_for_key(&key).title;
            if let Some(parent) = source_panel_id
                && self.panels.contains_key(&parent)
            {
                self.open_child_from(parent, NavTarget::new(kind, arg, label), false);
            } else {
                let _ = self.launch_into_new_locus_id(key);
            }
            return true;
        }
        self.open_external_url(url);
        false
    }

    pub fn request_attachment_download(
        &mut self,
        panel_id: PanelId,
        message_id: &str,
        attachment_id: &str,
    ) {
        let Some(PanelState::MailThread { thread_id, .. }) =
            self.panels.get(&panel_id).map(|p| &p.state)
        else {
            return;
        };
        let Some(thread) = self.store.mail.threads.iter().find(|t| t.id == *thread_id) else {
            return;
        };
        let Some(msg) = thread.messages.iter().find(|m| m.id == message_id) else {
            return;
        };
        let Some(att) = msg.attachments.iter().find(|a| a.id == attachment_id) else {
            return;
        };
        if att.downloaded
            && let Some(ref lp) = att.local_path
            && !lp.is_empty()
        {
            let meta = crate::files_model::FileCardAttachmentMeta {
                filename: att.filename.clone(),
                mime_type: att.mime_type.clone(),
                size_bytes: att.size_bytes,
                message_id: Some(msg.id.clone()),
                draft_id: None,
            };
            let local_path = lp.clone();
            self.open_mail_attachment_card(Some(panel_id), local_path, meta);
            return;
        }
        self.pending_attachment_panels
            .insert((msg.id.clone(), att.id.clone()), panel_id);
        self.effects.push(Effect::MailDownloadAttachment {
            account_id: thread.account_id.clone(),
            message_id: msg.id.clone(),
            attachment_id: att.id.clone(),
            filename: att.filename.clone(),
        });
    }

    pub fn set_mail_fts_matches(&mut self, matches: Option<Vec<String>>) {
        self.store.mail_fts_matches = matches;
    }

    pub fn note_active_thread_changed(&mut self, thread_id: &str) {
        if self.manual_unread_thread.as_deref() != Some(thread_id) {
            self.manual_unread_thread = None;
        }
        if let Some((ref pending_tid, _)) = self.pending_auto_read
            && pending_tid != thread_id
        {
            self.pending_auto_read = None;
        }
    }

    /// Records explicit user interaction and arms/updates the logical-clock 650ms preview dwell.
    /// Cold-boot hydration never triggers auto-read until this has been called at least once.
    pub fn note_user_interaction(&mut self, now_ms: u64) {
        self.last_clock_ms = now_ms;
        self.has_user_interacted = true;
        if now_ms > self.logical_now_ms {
            self.logical_now_ms = now_ms;
        }
        self.schedule_auto_read_dwell(now_ms);
    }

    /// Re-evaluates the pending 650ms dwell timer against the current active unread thread or RSS article.
    pub fn schedule_auto_read_dwell(&mut self, now_ms: u64) {
        self.last_clock_ms = now_ms;
        if !self.has_user_interacted {
            self.pending_auto_read = None;
            self.pending_rss_auto_read = None;
            return;
        }
        match self.active_unread_thread_id() {
            Some(tid) => {
                let keep_existing = self
                    .pending_auto_read
                    .as_ref()
                    .is_some_and(|(cur, _)| *cur == tid);
                if !keep_existing {
                    self.pending_auto_read = Some((tid, now_ms));
                }
            }
            None => {
                self.pending_auto_read = None;
            }
        }
        self.schedule_rss_auto_read_dwell(now_ms);
    }

    /// Cancels any armed dwell countdown (e.g. when the window loses OS focus).
    pub fn pause_auto_read_dwell(&mut self) {
        self.pending_auto_read = None;
        self.pending_rss_auto_read = None;
    }

    /// Returns the earliest logical timestamp (`now_ms`) when any armed dwell or RSS undo timer matures.
    pub fn next_auto_read_deadline_ms(&self) -> Option<u64> {
        let mail_dl = if self.has_user_interacted {
            self.pending_auto_read
                .as_ref()
                .map(|(_, started)| started.saturating_add(AUTO_READ_DWELL_MS))
        } else {
            None
        };
        let rss_dl = self.next_rss_auto_read_deadline_ms();
        let undo_dl = self.next_rss_undo_deadline_ms();
        [mail_dl, rss_dl, undo_dl].into_iter().flatten().min()
    }

    /// Advances logical-clock dwell & 10s RSS Undo timers.
    pub fn tick_auto_read(&mut self, now_ms: u64, window_active: bool) -> bool {
        self.last_clock_ms = now_ms;
        let mut changed = self.tick_rss_undo_alerts(now_ms);
        if self.tick_rss_auto_read(now_ms, window_active) {
            changed = true;
        }
        if !self.has_user_interacted || !window_active {
            return changed;
        }
        let Some((pending_tid, started_ms)) = self.pending_auto_read.clone() else {
            return changed;
        };
        if self.active_unread_thread_id().as_deref() != Some(pending_tid.as_str()) {
            self.pending_auto_read = None;
            return changed;
        }
        if now_ms.saturating_sub(started_ms) < AUTO_READ_DWELL_MS {
            return changed;
        }
        self.pending_auto_read = None;
        self.mark_thread_read(&pending_tid) || changed
    }

    pub fn is_thread_unread(&self, thread_id: &str) -> bool {
        if self.store.mail_live_mode {
            self.store
                .mail
                .threads
                .iter()
                .any(|t| t.id == thread_id && t.unread)
        } else {
            self.store
                .threads
                .iter()
                .any(|t| t.id == thread_id && t.unread)
        }
    }

    /// Records explicit `expanded = true` overrides for non-last unread messages in `thread_id`
    /// on any currently-open `MailThread` panel before transitioning them from unread -> read,
    /// ensuring open messages never unexpectedly collapse while the user is reading them.
    pub(super) fn preserve_unread_expanded_for_messages(
        &mut self,
        thread_id: &str,
        messages: &[crate::mail_model::MailMessageRecord],
    ) {
        let total = messages.len();
        let non_last_unread: Vec<String> = messages
            .iter()
            .enumerate()
            .filter(|&(idx, m)| idx + 1 < total && m.unread)
            .map(|(_, m)| m.id.clone())
            .collect();
        if non_last_unread.is_empty() {
            return;
        }
        for panel in self.panels.values_mut() {
            if let PanelState::MailThread {
                thread_id: tid,
                expanded_msgs,
                ..
            } = &mut panel.state
                && tid == thread_id
            {
                for mid in &non_last_unread {
                    expanded_msgs.entry(mid.clone()).or_insert(true);
                }
            }
        }
    }

    /// Preserves non-last unread expanded messages for `thread_id` using the current in-memory store.
    pub(super) fn preserve_unread_expanded_from_store(&mut self, thread_id: &str) {
        let msgs = self
            .store
            .mail
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| t.messages.clone());
        if let Some(msgs) = msgs {
            self.preserve_unread_expanded_for_messages(thread_id, &msgs);
        }
    }

    fn retain_thread_in_filtered_inboxes(&mut self, thread_id: &str) {
        for panel in self.panels.values_mut() {
            if let PanelState::MailInbox { list, .. } = &mut panel.state
                && !list.filter_text.trim().is_empty()
                && list.cursor_key.as_deref() == Some(thread_id)
            {
                list.retain_key(thread_id);
            }
        }
    }

    /// Marks `thread_id` as read optimistically (emitting `Effect::MailSetFlags` in live mode)
    /// unless the user just explicitly marked this exact thread Unread via `m`.
    /// Preserves the visual expansion state of any currently-open thread messages so instant read
    /// never collapses an older unread message while the user is reading it, and retains the row
    /// under `@unread` filters until the cursor moves.
    pub fn mark_thread_read(&mut self, thread_id: &str) -> bool {
        if self.manual_unread_thread.as_deref() == Some(thread_id) {
            return false;
        }
        if self.store.mail_live_mode {
            let mut newly_read_non_last: Vec<String> = Vec::new();
            let account_id = {
                let Some(t) = self
                    .store
                    .mail
                    .threads
                    .iter_mut()
                    .find(|t| t.id == thread_id)
                else {
                    return false;
                };
                if !t.unread {
                    return false;
                }
                t.unread = false;
                let total = t.messages.len();
                for (idx, m) in t.messages.iter_mut().enumerate() {
                    if m.unread {
                        if idx + 1 < total {
                            newly_read_non_last.push(m.id.clone());
                        }
                        m.unread = false;
                    }
                }
                t.account_id.clone()
            };
            // Record an explicit expanded override for each non-last message whose `default_open`
            // just changed from `true` (unread) to `false` (read) so open panels never collapse
            // (idempotent — even repeated read/unread flips can never double-toggle & collapse!).
            if !newly_read_non_last.is_empty() {
                for panel in self.panels.values_mut() {
                    if let PanelState::MailThread {
                        thread_id: tid,
                        expanded_msgs,
                        ..
                    } = &mut panel.state
                        && tid == thread_id
                    {
                        for mid in &newly_read_non_last {
                            expanded_msgs.entry(mid.clone()).or_insert(true);
                        }
                    }
                }
            }
            self.retain_thread_in_filtered_inboxes(thread_id);
            let eid = self.effects.push(Effect::MailSetFlags {
                account_id,
                thread_ids: vec![thread_id.to_string()],
                unread: Some(false),
                starred: None,
            });
            self.optimistic_unread
                .insert(thread_id.to_string(), (false, eid));
            return true;
        }
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == thread_id) {
            if !t.unread {
                return false;
            }
            t.unread = false;
            self.retain_thread_in_filtered_inboxes(thread_id);
            return true;
        }
        false
    }

    /// Returns the currently focused or previewed `mail.thread` ID if it is unread, visible
    /// (no modal overlay or Overview covering it), and eligible for dwell auto-mark-read.
    pub fn active_unread_thread_id(&self) -> Option<String> {
        if self.overview_open || self.overlay != super::OverlayMode::None {
            return None;
        }
        let candidate_pid = self
            .focused_panel_id()
            .filter(|pid| {
                matches!(
                    self.panels.get(pid).map(|p| &p.state),
                    Some(PanelState::MailThread { .. })
                )
            })
            .or_else(|| {
                self.preview_panel_id().filter(|pid| {
                    matches!(
                        self.panels.get(pid).map(|p| &p.state),
                        Some(PanelState::MailThread { .. })
                    )
                })
            })?;
        let PanelState::MailThread { thread_id, .. } = &self.panels.get(&candidate_pid)?.state
        else {
            return None;
        };
        if self.manual_unread_thread.as_deref() == Some(thread_id.as_str()) {
            return None;
        }
        self.is_thread_unread(thread_id)
            .then(|| thread_id.clone())
    }

    pub(super) fn mark_focused_thread_read_if_mail(&mut self) {
        enum FocusedKind {
            MailThread(String),
            RssArticle(String),
            RssArticlesFilter(String),
        }
        let kind = self.focused_panel_id().and_then(|pid| {
            match self.panels.get(&pid).map(|p| &p.state) {
                Some(PanelState::MailThread { thread_id, .. }) => {
                    Some(FocusedKind::MailThread(thread_id.clone()))
                }
                Some(PanelState::RssArticle { article_id, .. }) => {
                    Some(FocusedKind::RssArticle(article_id.clone()))
                }
                Some(PanelState::RssArticles { list, .. })
                    if self.store.rss_live_mode
                        && list.filter_text != self.store.rss.active_filter =>
                {
                    Some(FocusedKind::RssArticlesFilter(list.filter_text.clone()))
                }
                _ => None,
            }
        });
        match kind {
            Some(FocusedKind::MailThread(tid)) => {
                self.note_active_thread_changed(&tid);
                self.mark_thread_read(&tid);
            }
            Some(FocusedKind::RssArticle(aid)) => {
                self.note_active_rss_article_changed(&aid);
                self.mark_rss_article_seen(&aid);
            }
            Some(FocusedKind::RssArticlesFilter(filter)) => {
                self.store.rss.active_filter = filter.clone();
                self.effects.push_ephemeral(Effect::RssQueryArticles {
                    filter,
                    persist_filter: false,
                });
            }
            None => {}
        }
    }

    /// Emits `Effect::MailFetchImages` for any unresolved remote images OR unresolved inline `cid:`
    /// images inside `thread_id` (skipping remote images in Spam and Trash for privacy).
    pub fn ensure_thread_images_requested(&mut self, thread_id: &str) {
        self.ensure_thread_images_requested_inner(thread_id, false);
    }

    /// Explicit thread-open variant that also retries previously failed remote images (e.g. after
    /// transient offline/DNS failure once connectivity returns).
    pub fn ensure_thread_images_requested_on_open(&mut self, thread_id: &str) {
        self.ensure_thread_images_requested_inner(thread_id, true);
    }

    fn ensure_thread_images_requested_inner(&mut self, thread_id: &str, retry_failed: bool) {
        if !self.store.mail_live_mode {
            return;
        }
        let Some(thread) = self.store.mail.threads.iter().find(|t| t.id == thread_id) else {
            return;
        };
        let is_spam_or_trash = matches!(thread.folder, MailFolder::Spam | MailFolder::Trash);
        let mut urls = Vec::new();
        let mut has_unresolved_cid = false;
        for msg in &thread.messages {
            if let Some(ref doc) = msg.reader_doc {
                if !is_spam_or_trash {
                    collect_missing_image_urls(
                        &doc.blocks,
                        &self.requested_image_urls,
                        retry_failed,
                        &mut urls,
                    );
                }
                if doc_has_unresolved_cid(&doc.blocks, retry_failed) {
                    has_unresolved_cid = true;
                }
            }
            if let Some(ref doc) = msg.original_doc {
                if !is_spam_or_trash {
                    collect_missing_image_urls(
                        &doc.blocks,
                        &self.requested_image_urls,
                        retry_failed,
                        &mut urls,
                    );
                }
                if doc_has_unresolved_cid(&doc.blocks, retry_failed) {
                    has_unresolved_cid = true;
                }
            }
        }
        let cid_key = (
            thread.id.clone(),
            thread.last_message_at,
            thread.message_count,
        );
        if retry_failed {
            self.requested_cid_threads
                .retain(|(tid, _, _)| tid != &thread.id);
        }
        let needs_cid_fetch = has_unresolved_cid && self.requested_cid_threads.insert(cid_key);
        if urls.is_empty() && !needs_cid_fetch {
            return;
        }
        for u in &urls {
            self.requested_image_urls.insert(u.clone());
        }
        self.effects.push(Effect::MailFetchImages {
            message_id: thread_id.to_string(),
            urls,
        });
    }

    /// Emits `Effect::MailLoadThread` when an opened/previewed thread only has its summary header loaded.
    pub fn request_thread_load_if_needed(&mut self, thread_id: &str) {
        if !self.store.mail_live_mode {
            return;
        }
        let needs_load = self
            .store
            .mail
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .is_some_and(|t| !t.messages_loaded);
        if needs_load && self.pending_thread_loads.insert(thread_id.to_string()) {
            self.effects.push(Effect::MailLoadThread {
                thread_id: thread_id.to_string(),
            });
        }
    }

    /// Clears a pending thread load when SQLite returns `None` or an error so future retries aren't wedged.
    pub fn apply_mail_thread_load_failed(&mut self, thread_id: &str) {
        self.pending_thread_loads.remove(thread_id);
    }

    /// Applies a single lazy-loaded `MailThreadRecord` (full messages, attachments, and `RichDoc`s).
    pub fn apply_mail_thread_loaded(&mut self, mut loaded: MailThreadRecord) {
        let tid = loaded.id.clone();
        self.pending_thread_loads.remove(&tid);
        if self.optimistic_deleted.contains_key(&tid) {
            return;
        }
        if let Some(&(desired_unread, _)) = self.optimistic_unread.get(&tid) {
            if !desired_unread {
                self.preserve_unread_expanded_for_messages(&tid, &loaded.messages);
            }
            reconcile_thread_optimistic_unread(&mut loaded, desired_unread);
        }
        if let Some(&(desired_folder, _)) = self.optimistic_folder.get(&tid) {
            loaded.folder = desired_folder;
        }
        if !self.optimistic_discarded_drafts.is_empty() {
            let discarded_rids: Vec<&str> = self
                .optimistic_discarded_drafts
                .values()
                .filter_map(|(rid, _)| rid.as_deref())
                .collect();
            let before = loaded.messages.len();
            loaded.messages.retain(|m| {
                !(m.is_draft && discarded_rids.contains(&m.remote_message_id.as_str()))
            });
            if loaded.messages.len() != before {
                loaded.has_draft = loaded.messages.iter().any(|m| m.is_draft)
                    || self.store.mail.drafts.iter().any(|d| {
                        !self.optimistic_discarded_drafts.contains_key(&d.id)
                            && d.lifecycle != DraftLifecycle::Sent
                            && d.thread_id.as_deref() == Some(loaded.id.as_str())
                    });
            }
        }
        if let Some(slot) = self.store.mail.threads.iter_mut().find(|t| t.id == tid) {
            *slot = loaded;
        }
        self.ensure_thread_images_requested(&tid);
    }

    pub(super) fn ensure_visible_mail_threads_images_requested(&mut self) {
        if !self.store.mail_live_mode {
            return;
        }
        let fs_pid = self.active_fullscreen_panel();
        let open_tids: Vec<String> = self
            .panels
            .iter()
            .filter(|&(&pid, _)| fs_pid.is_none() || fs_pid == Some(pid))
            .filter_map(|(_, p)| match &p.state {
                PanelState::MailThread { thread_id, .. } => Some(thread_id.clone()),
                _ => None,
            })
            .collect();
        for tid in open_tids {
            self.request_thread_load_if_needed(&tid);
            self.ensure_thread_images_requested(&tid);
        }
    }

    /// Hydrates live Gmail/Fastmail state from SQLite (`superapp-mail`).
    pub fn apply_mail_hydration(&mut self, mut hydration: MailHydration) {
        let was_live = self.store.mail_live_mode;
        let prev_account_count = self.store.mail.accounts.len();
        let prev_account_services: std::collections::HashMap<String, (bool, bool, usize)> = self
            .store
            .mail
            .accounts
            .iter()
            .map(|a| {
                (
                    a.id.clone(),
                    (a.mail_enabled, a.calendar_enabled, a.granted_scopes.len()),
                )
            })
            .collect();

        // Preserve already-loaded full message bodies for threads that arrived as lightweight
        // summaries in this hydration snapshot (and haven't changed message_count/last_message_at).
        let open_tids: std::collections::HashSet<String> = self
            .panels
            .values()
            .filter_map(|p| match &p.state {
                PanelState::MailThread { thread_id, .. } => Some(thread_id.clone()),
                _ => None,
            })
            .collect();
        let mut prev_loaded: std::collections::HashMap<String, (i64, u32, bool, Vec<_>)> =
            std::collections::HashMap::new();
        for old in std::mem::take(&mut self.store.mail.threads) {
            if old.messages_loaded && open_tids.contains(&old.id) {
                prev_loaded.insert(
                    old.id,
                    (
                        old.last_message_at,
                        old.message_count,
                        old.has_draft,
                        old.messages,
                    ),
                );
            }
        }
        hydration
            .threads
            .retain(|t| !self.optimistic_deleted.contains_key(&t.id));
        if !self.optimistic_discarded_drafts.is_empty() {
            let discarded_rids: Vec<String> = self
                .optimistic_discarded_drafts
                .values()
                .filter_map(|(rid, _)| rid.clone())
                .collect();
            let mut touched_tids: Vec<String> = Vec::new();
            hydration.drafts.retain(|d| {
                let drop_it = self.optimistic_discarded_drafts.contains_key(&d.id)
                    || d.remote_draft_id
                        .as_ref()
                        .is_some_and(|rid| discarded_rids.contains(rid));
                if drop_it && let Some(ref tid) = d.thread_id {
                    touched_tids.push(tid.clone());
                }
                !drop_it
            });
            for t in &mut hydration.threads {
                let before = t.messages.len();
                t.messages.retain(|m| {
                    !(m.is_draft && discarded_rids.contains(&m.remote_message_id))
                });
                if t.messages.len() != before || touched_tids.contains(&t.id) {
                    t.has_draft = t.messages.iter().any(|m| m.is_draft)
                        || hydration.drafts.iter().any(|d| {
                            d.lifecycle != DraftLifecycle::Sent
                                && (d.thread_id.as_deref() == Some(t.id.as_str())
                                    || (d.account_id == t.account_id
                                        && !t.remote_thread_id.is_empty()
                                        && d.remote_thread_id.as_deref()
                                            == Some(t.remote_thread_id.as_str())))
                        });
                }
            }
        }
        if !self.optimistic_saved_drafts.is_empty() {
            for (did, entry) in &mut self.optimistic_saved_drafts {
                if self.optimistic_discarded_drafts.contains_key(did) {
                    continue;
                }
                if let Some(srv) = hydration.drafts.iter_mut().find(|d| d.id == *did) {
                    // Always remember the latest canonical hydrated row before overlaying so
                    // releasing `entry.effect_id` can immediately reconcile server-side
                    // normalization (e.g. stripped oversized attachments or `SavedServer`)
                    // without waiting for another unrelated hydration.
                    entry.last_hydrated = Some(srv.clone());
                    if !draft_content_matches(srv, srv.body_plain.as_str(), &entry.saved) {
                        let mut merged = entry.saved.clone();
                        if srv.account_id == merged.account_id && srv.remote_draft_id.is_some() {
                            merged.remote_draft_id = srv.remote_draft_id.clone();
                        }
                        for att in &mut merged.attachments {
                            if let Some(srv_att) =
                                srv.attachments.iter().find(|a| a.id == att.id)
                                && srv_att.downloaded
                                && srv_att.local_path.is_some()
                            {
                                att.local_path = srv_att.local_path.clone();
                                att.downloaded = true;
                            }
                        }
                        merged.forwarding_attachments_pending = (merged
                            .forwarding_attachments_pending
                            && merged.attachments.is_empty())
                            || merged
                                .attachments
                                .iter()
                                .any(|a| !a.downloaded || a.local_path.is_none());
                        merged.last_error = srv.last_error.clone();
                        *srv = merged;
                    }
                } else {
                    hydration.drafts.push(entry.saved.clone());
                }
            }
        }
        let mut newly_read_expanded: Vec<(String, Vec<String>)> = Vec::new();
        for t in &mut hydration.threads {
            if t.messages_loaded {
                self.pending_thread_loads.remove(&t.id);
            } else if let Some((prev_ts, prev_cnt, prev_has_draft, prev_msgs)) =
                prev_loaded.remove(&t.id)
                && prev_ts == t.last_message_at
                && prev_cnt == t.message_count
                && prev_has_draft == t.has_draft
            {
                t.messages = prev_msgs;
                t.messages_loaded = true;
            }
            if let Some(&(desired_unread, _)) = self.optimistic_unread.get(&t.id) {
                if !desired_unread && t.messages_loaded {
                    let last_non_draft = t.messages.iter().rposition(|m| !m.is_draft);
                    let mids: Vec<String> = t
                        .messages
                        .iter()
                        .enumerate()
                        .filter(|&(idx, m)| !m.is_draft && Some(idx) != last_non_draft && m.unread)
                        .map(|(_, m)| m.id.clone())
                        .collect();
                    if !mids.is_empty() {
                        newly_read_expanded.push((t.id.clone(), mids));
                    }
                }
                reconcile_thread_optimistic_unread(t, desired_unread);
            }
            if let Some(&(desired_folder, _)) = self.optimistic_folder.get(&t.id) {
                t.folder = desired_folder;
            }
        }
        for (tid, mids) in newly_read_expanded {
            for panel in self.panels.values_mut() {
                if let PanelState::MailThread {
                    thread_id,
                    expanded_msgs,
                    ..
                } = &mut panel.state
                    && *thread_id == tid
                {
                    for mid in &mids {
                        expanded_msgs.entry(mid.clone()).or_insert(true);
                    }
                }
            }
        }

        self.store.mail_live_mode = true;
        self.store.mail = hydration;

        self.reconcile_open_draft_panels();

        // If a newly connected account succeeded, or an existing account completed
        // re-consent (adding Calendar/Mail scopes), close any submitted setup panels.
        let account_upgraded = self.store.mail.accounts.len() > prev_account_count
            || self.store.mail.accounts.iter().any(|a| {
                prev_account_services.get(&a.id).is_some_and(|&(m, c, sc)| {
                    (a.mail_enabled && !m)
                        || (a.calendar_enabled && !c)
                        || a.granted_scopes.len() > sc
                })
            });
        if account_upgraded {
            let setup_pids: Vec<PanelId> = self
                .panels
                .iter()
                .filter_map(|(&pid, p)| {
                    matches!(
                        p.state,
                        PanelState::MailAccountSetup {
                            submitted: true,
                            ..
                        }
                    )
                    .then_some(pid)
                })
                .collect();
            for pid in setup_pids {
                self.close_panel_preserving_terminals(pid);
            }
        }

        // On first transition to live mode:
        // - If booted via `ShellState::fresh_start` (no saved workspace), open the first live Inbox
        //   thread (or `mail.accounts` when no accounts are connected) as Preview if the user has
        //   not already opened other panels.
        // - Otherwise, if booted via `ShellState::demo`, replace the seeded `thr-101` preview cleanly.
        if !was_live {
            if self.needs_initial_mail_preview {
                self.needs_initial_mail_preview = false;
                if self.loci.len() == 1
                    && self.loci[0].main.panels.len() == 1
                    && self.loci[0].sidebar.is_empty()
                {
                    let inbox_pid = self.loci[0].main.panels[0];
                    if self
                        .panels
                        .get(&inbox_pid)
                        .is_some_and(|p| p.key.kind == "mail.inbox")
                    {
                        if let Some(first_live) = self
                            .store
                            .mail
                            .threads
                            .iter()
                            .find(|t| t.folder == MailFolder::Inbox)
                            .cloned()
                        {
                            let target =
                                NavTarget::new("mail.thread", &first_live.id, &first_live.subject);
                            self.open_child_from(inbox_pid, target, true);
                        } else if self.store.mail.accounts.is_empty() {
                            let target =
                                NavTarget::new("mail.accounts", "all", "Mail Accounts");
                            self.open_child_from(inbox_pid, target, true);
                        }
                    }
                }
            } else {
                let demo_inbox = self
                    .panels
                    .iter()
                    .find(|(_, p)| p.key.kind == "mail.inbox")
                    .map(|(&pid, _)| pid);
                let demo_thread = self
                    .panels
                    .iter()
                    .find(|(_, p)| p.key.kind == "mail.thread" && p.key.arg == "thr-101")
                    .map(|(&pid, _)| pid);

                if let (Some(inbox_pid), Some(thr_pid)) = (demo_inbox, demo_thread) {
                    if let Some(first_live) = self
                        .store
                        .mail
                        .threads
                        .iter()
                        .find(|t| t.folder == MailFolder::Inbox)
                        .cloned()
                    {
                        let target =
                            NavTarget::new("mail.thread", &first_live.id, &first_live.subject);
                        self.open_child_from(inbox_pid, target, true);
                    } else if self.store.mail.accounts.is_empty() {
                        let target = NavTarget::new("mail.accounts", "all", "Mail Accounts");
                        self.open_child_from(inbox_pid, target, true);
                    } else {
                        self.close_panel_preserving_terminals(thr_pid);
                    }
                }
            }
        }

        // Request any missing remote images for currently open/previewed mail threads immediately.
        self.ensure_visible_mail_threads_images_requested();
    }

    pub fn apply_mail_effect_outcome(
        &mut self,
        effect_id: Option<u64>,
        ok: bool,
        message: String,
    ) {
        if ok {
            if let Some(eid) = effect_id {
                self.effects.mark_applied(eid);
                self.optimistic_unread
                    .retain(|_, (_, pending_eid)| *pending_eid != eid);
                self.optimistic_folder
                    .retain(|_, (_, pending_eid)| *pending_eid != eid);
                self.optimistic_deleted
                    .retain(|_, pending_eid| *pending_eid != eid);
                self.optimistic_discarded_drafts
                    .retain(|_, (_, pending_eid)| *pending_eid != eid);
                self.release_optimistic_saved_drafts(eid, true);
            }
            return;
        }
        // Unlock any submitted account setup panel so the user can retry immediately.
        for panel in self.panels.values_mut() {
            if let PanelState::MailAccountSetup { submitted, .. } = &mut panel.state {
                *submitted = false;
            }
        }
        if let Some(eid) = effect_id {
            self.effects.mark_failed(eid, message.clone());
            // Permanent deletes & draft discards/saves do not auto-retry; release immediately so hydration stays accurate.
            self.optimistic_deleted
                .retain(|_, pending_eid| *pending_eid != eid);
            self.optimistic_discarded_drafts
                .retain(|_, (_, pending_eid)| *pending_eid != eid);
            self.release_optimistic_saved_drafts(eid, message.starts_with("Draft saved locally"));
            // Keep optimistic flag/folder protection active while an op is transiently queued
            // for retry, but release immediately if the op permanently failed (e.g. 10 retries).
            if !message.contains("queued for retry") {
                self.optimistic_unread
                    .retain(|_, (_, pending_eid)| *pending_eid != eid);
                self.optimistic_folder
                    .retain(|_, (_, pending_eid)| *pending_eid != eid);
            }
        }
        let short_msg = super::sanitize_single_line(&message, 84);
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

    /// Updates or creates the single live 10-second Undo-Send countdown alert in the footer.
    pub fn apply_pending_send_tick(
        &mut self,
        draft_id: String,
        to: String,
        remaining_secs: u16,
    ) {
        let short_to: String = to.chars().take(28).collect();
        let msg = format!("Sending to {} in {}s", short_to, remaining_secs);
        if let Some(existing) = self.global_alerts.iter_mut().find(|a| {
            matches!(&a.action, GlobalAlertAction::CancelPendingSend { draft_id: did } if *did == draft_id)
        }) {
            existing.message = msg;
            return;
        }
        self.push_global_alert(
            msg,
            Tone::Signal,
            "Undo",
            GlobalAlertAction::CancelPendingSend { draft_id },
            None,
        );
    }

    pub fn clear_pending_send(&mut self, draft_id: &str) {
        self.global_alerts.retain(|a| {
            !matches!(&a.action, GlobalAlertAction::CancelPendingSend { draft_id: did } if did == draft_id)
        });
    }

    /// Opens a server/SQLite-prepared Reply, Reply All, or Forward draft (with preserved rich HTML).
    pub fn open_prepared_draft(&mut self, draft: MailDraftRecord) {
        let draft_id = draft.id.clone();
        let title = if draft.subject.trim().is_empty() {
            "New Draft".into()
        } else {
            draft.subject.clone()
        };
        if let Some(existing) = self.store.mail.drafts.iter_mut().find(|d| d.id == draft_id) {
            *existing = draft;
        } else {
            self.store.mail.drafts.insert(0, draft);
        }
        let target = NavTarget::new("mail.draft", format!("draft:{}", draft_id), title);
        if let Some(fid) = self.focused_panel_id() {
            self.open_child_from(fid, target, false);
        } else {
            self.launch_into_new_locus(PanelKey::new(target.kind, target.arg));
        }
    }

    /// Opens a new compose draft populated from an OS `mailto:` URI (or 1-click mailto unsubscribe).
    pub fn open_mailto_draft(&mut self, payload: MailtoPayload) {
        let (account_id, alias_id, from_address, from_name) =
            if let Some(a) = self
                .store
                .mail
                .all_aliases()
                .find(|a| a.is_default)
                .or_else(|| self.store.mail.all_aliases().next())
            {
                (
                    a.account_id.clone(),
                    a.id.clone(),
                    a.email.clone(),
                    a.display_name.clone(),
                )
            } else {
                (String::new(), String::new(), String::new(), String::new())
            };

        let draft_id = crate::apps::mail::allocate_unique_draft_id("draft-mailto", &self.store);
        let draft = MailDraftRecord {
            id: draft_id,
            account_id,
            alias_id,
            from_address,
            from_name,
            remote_draft_id: None,
            remote_thread_id: None,
            thread_id: None,
            in_reply_to: None,
            references: None,
            to: payload.to,
            cc: payload.cc,
            subject: payload.subject,
            body_plain: payload.body,
            include_quoted: false,
            quoted: QuotedRichContent::default(),
            attachments: Vec::new(),
            forwarding_attachments_pending: false,
            lifecycle: DraftLifecycle::Editing,
            send_after_ms: None,
            last_error: None,
        };
        self.open_prepared_draft(draft);
    }

    /// Merges server-owned metadata (`remote_draft_id`, already-downloaded attachment paths) from
    /// any existing `store.mail.drafts` entry, upserts `draft` into `self.store.mail.drafts`, and
    /// returns the canonical merged draft.
    pub(super) fn upsert_store_draft(&mut self, mut draft: MailDraftRecord) -> MailDraftRecord {
        if let Some(existing) = self.store.mail.drafts.iter_mut().find(|d| d.id == draft.id) {
            if existing.account_id == draft.account_id
                && draft.remote_draft_id.is_none()
                && existing.remote_draft_id.is_some()
            {
                draft.remote_draft_id = existing.remote_draft_id.clone();
            }
            for att in &mut draft.attachments {
                if (!att.downloaded || att.local_path.is_none())
                    && let Some(prev_att) = existing.attachments.iter().find(|a| a.id == att.id)
                    && prev_att.downloaded
                    && prev_att.local_path.is_some()
                {
                    att.local_path = prev_att.local_path.clone();
                    att.downloaded = true;
                }
            }
            draft.forwarding_attachments_pending = (draft.forwarding_attachments_pending
                && draft.attachments.is_empty())
                || draft
                    .attachments
                    .iter()
                    .any(|a| !a.downloaded || a.local_path.is_none());
            *existing = draft.clone();
        } else {
            self.store.mail.drafts.push(draft.clone());
        }
        draft
    }

    /// Reconciles open `MailDraft` panels with canonical `self.store.mail.drafts` without
    /// overwriting dirty user edits.
    fn reconcile_open_draft_panels(&mut self) {
        for panel in self.panels.values_mut() {
            if let PanelState::MailDraft {
                draft,
                body,
                sent,
                dirty,
                undo_requested,
                restore_state,
                ..
            } = &mut panel.state
            {
                if *restore_state != crate::apps::DraftRestoreState::Ready {
                    if let Some(updated) = self.store.mail.drafts.iter().find(|d| d.id == draft.id)
                    {
                        **draft = updated.clone();
                        *body = crate::panel::LocalUndoStack::new(updated.body_plain.clone());
                        *sent = matches!(
                            updated.lifecycle,
                            DraftLifecycle::Sent
                                | DraftLifecycle::QueuedSend
                                | DraftLifecycle::Sending
                        );
                        *dirty = false;
                        *undo_requested = false;
                        *restore_state = crate::apps::DraftRestoreState::Ready;
                    } else if self.store.mail_live_mode {
                        // Canonical draft was sent or deleted before restart: stay blank/read-only
                        // so placeholder data can never be edited or saved over the draft ID.
                        *dirty = false;
                        *restore_state = crate::apps::DraftRestoreState::Missing;
                    }
                    continue;
                }
                if let Some(updated) = self.store.mail.drafts.iter().find(|d| d.id == draft.id) {
                    if updated.account_id == draft.account_id {
                        draft.remote_draft_id = updated.remote_draft_id.clone();
                    }
                    draft.last_error = updated.last_error.clone();
                    // Always merge newly downloaded forwarded attachment paths even while the user is typing!
                    if !*dirty {
                        draft.attachments = updated.attachments.clone();
                    } else {
                        for local_att in &mut draft.attachments {
                            if let Some(srv_att) =
                                updated.attachments.iter().find(|a| a.id == local_att.id)
                                && srv_att.downloaded
                                && srv_att.local_path.is_some()
                            {
                                local_att.local_path = srv_att.local_path.clone();
                                local_att.downloaded = true;
                            }
                        }
                        if !updated.forwarding_attachments_pending {
                            draft.attachments.retain(|a| {
                                (a.downloaded && a.local_path.is_some())
                                    || updated.attachments.iter().any(|u| u.id == a.id)
                            });
                        }
                    }
                    draft.forwarding_attachments_pending = updated.forwarding_attachments_pending
                        || draft
                            .attachments
                            .iter()
                            .any(|a| !a.downloaded || a.local_path.is_none());

                    // Only unlock a queued composer when Undo was explicitly requested OR after a
                    // live transmission attempt transitions `Sending -> Failed` (blocks stale pre-send hydrations!).
                    if updated.lifecycle == DraftLifecycle::Failed
                        && (!*sent || draft.lifecycle == DraftLifecycle::Sending)
                    {
                        *sent = false;
                        *undo_requested = false;
                        draft.lifecycle = DraftLifecycle::Failed;
                    } else if *sent
                        && *undo_requested
                        && updated.lifecycle == DraftLifecycle::Editing
                        && updated.send_after_ms.is_none()
                    {
                        *sent = false;
                        *undo_requested = false;
                        draft.lifecycle = DraftLifecycle::Editing;
                    } else if *sent && updated.lifecycle == DraftLifecycle::Sending {
                        *undo_requested = false;
                        draft.lifecycle = DraftLifecycle::Sending;
                    } else if !*dirty && !*sent {
                        draft.lifecycle = updated.lifecycle;
                    }
                } else if *sent
                    && matches!(
                        draft.lifecycle,
                        DraftLifecycle::QueuedSend | DraftLifecycle::Sending
                    )
                {
                    // Draft was successfully transmitted and deleted from `drafts` table.
                    *undo_requested = false;
                    draft.lifecycle = DraftLifecycle::Sent;
                }
            }
        }
    }

    fn release_optimistic_saved_drafts(&mut self, eid: u64, reconcile_canonical: bool) {
        let matched_ids: Vec<String> = self
            .optimistic_saved_drafts
            .iter()
            .filter_map(|(did, entry)| (entry.effect_id == eid).then_some(did.clone()))
            .collect();
        if matched_ids.is_empty() {
            return;
        }
        let mut reconciled_any = false;
        for did in matched_ids {
            let Some(entry) = self.optimistic_saved_drafts.remove(&did) else {
                continue;
            };
            if !reconcile_canonical || self.optimistic_discarded_drafts.contains_key(&did) {
                continue;
            }
            let Some(canonical) = entry.last_hydrated else {
                continue;
            };
            if let Some(slot) = self.store.mail.drafts.iter_mut().find(|d| d.id == did) {
                if !matches!(
                    slot.lifecycle,
                    DraftLifecycle::QueuedSend | DraftLifecycle::Sending | DraftLifecycle::Sent
                ) {
                    *slot = canonical;
                    reconciled_any = true;
                }
            } else {
                self.store.mail.drafts.push(canonical);
                reconciled_any = true;
            }
        }
        if reconciled_any {
            self.reconcile_open_draft_panels();
        }
    }

    /// Immediately updates `self.store.mail.drafts` and records an optimistic overlay entry keyed by
    /// `effect_id` so closing a draft panel or receiving stale `MailHydration` while `MailSaveDraft`
    /// is in flight can NEVER revert `store.mail.drafts` to pre-edit bytes.
    pub(super) fn record_optimistic_saved_draft(
        &mut self,
        draft: MailDraftRecord,
        effect_id: u64,
    ) {
        let merged = self.upsert_store_draft(draft);
        self.optimistic_saved_drafts.insert(
            merged.id.clone(),
            super::OptimisticSavedDraft {
                saved: merged,
                effect_id,
                last_hydrated: None,
            },
        );
    }

    fn enqueue_save_draft(&mut self, draft: MailDraftRecord) {
        let merged = self.upsert_store_draft(draft);
        let eid = self.effects.push(Effect::MailSaveDraft {
            draft: Box::new(merged.clone()),
        });
        self.optimistic_saved_drafts.insert(
            merged.id.clone(),
            super::OptimisticSavedDraft {
                saved: merged,
                effect_id: eid,
                last_hydrated: None,
            },
        );
    }

    /// Collects dirty live drafts ready for debounced server Drafts sync (`Effect::MailSaveDraft`).
    pub fn enqueue_dirty_draft_autosaves(&mut self) -> usize {
        if !self.store.mail_live_mode {
            return 0;
        }
        let existing_ids: std::collections::HashSet<String> = self
            .store
            .mail
            .drafts
            .iter()
            .map(|d| d.id.clone())
            .collect();
        let mut to_save = Vec::new();
        for panel in self.panels.values_mut() {
            if let PanelState::MailDraft {
                draft,
                body,
                sent,
                dirty,
                restore_state,
                ..
            } = &mut panel.state
                && *restore_state == crate::apps::DraftRestoreState::Ready
                && !*sent
                && *dirty
                && !draft.account_id.is_empty()
                && (existing_ids.contains(&draft.id)
                    || !draft.to.trim().is_empty()
                    || !draft.subject.trim().is_empty()
                    || !body.current().trim().is_empty()
                    || !draft.attachments.is_empty()
                    || draft.include_quoted)
            {
                draft.body_plain = body.current().clone();
                draft.lifecycle = DraftLifecycle::SyncingDraft;
                *dirty = false;
                to_save.push((**draft).clone());
            }
        }
        let count = to_save.len();
        for d in to_save {
            self.enqueue_save_draft(d);
        }
        count
    }

    pub fn has_dirty_live_drafts(&self) -> bool {
        if !self.store.mail_live_mode {
            return false;
        }
        self.panels.values().any(|p| {
            matches!(
                p.state,
                PanelState::MailDraft {
                    sent: false,
                    dirty: true,
                    restore_state: crate::apps::DraftRestoreState::Ready,
                    ..
                }
            )
        })
    }

    pub(crate) fn flush_closing_panel_draft(&mut self, panel_id: PanelId) {
        // Handle closing CalendarDraft panels first:
        // - If it was an untouched, untitled in-memory drag-create draft, drop its preview block
        //   from `store.calendar.drafts` immediately so abandoned drag-creates don't clutter the grid!
        // - If it has unsaved local edits in live mode, flush them to SQLite cleanly.
        if let Some(panel) = self.panels.get_mut(&panel_id)
            && let PanelState::CalendarDraft {
                draft,
                notes,
                dirty,
                restore_state,
                ..
            } = &mut panel.state
        {
            if *restore_state != crate::apps::DraftRestoreState::Ready {
                return;
            }
            let untouched_untitled_new = draft.event_id.is_none()
                && draft.revision <= 1
                && !*dirty
                && draft.lifecycle == crate::calendar_model::CalendarDraftLifecycle::Draft
                && draft.form.title.trim().is_empty()
                && notes.current().trim().is_empty();
            if untouched_untitled_new {
                let did = draft.id.clone();
                self.store.calendar.drafts.retain(|d| d.id != did);
            } else if *dirty && !draft.is_locked() && self.store.calendar.live_mode {
                draft.form.notes = notes.current().clone();
                draft.revision = draft.revision.saturating_add(1);
                draft.updated_at_ms = self.store.calendar.now_ms;
                *dirty = false;
                let snap = (**draft).clone();
                crate::apps::calendar::upsert_store_draft(&mut self.store, &snap);
                self.effects.push(Effect::CalendarSaveDraft {
                    draft: Box::new(snap),
                });
            }
            return;
        }
        if !self.store.mail_live_mode {
            return;
        }
        let existing_store_draft = self.panels.get(&panel_id).and_then(|p| match &p.state {
            PanelState::MailDraft { draft, .. } => self
                .store
                .mail
                .drafts
                .iter()
                .find(|d| d.id == draft.id)
                .cloned(),
            _ => None,
        });
        let maybe_draft = if let Some(panel) = self.panels.get_mut(&panel_id)
            && let PanelState::MailDraft {
                draft,
                body,
                sent: false,
                dirty,
                restore_state: crate::apps::DraftRestoreState::Ready,
                ..
            } = &mut panel.state
            && !draft.account_id.is_empty()
            && (*dirty
                || existing_store_draft
                    .as_ref()
                    .is_some_and(|ex| !draft_content_matches(draft, body.current().as_str(), ex)))
            && (existing_store_draft.is_some()
                || !draft.to.trim().is_empty()
                || !draft.subject.trim().is_empty()
                || !body.current().trim().is_empty()
                || !draft.attachments.is_empty()
                || draft.include_quoted)
        {
            draft.body_plain = body.current().clone();
            draft.lifecycle = DraftLifecycle::SyncingDraft;
            *dirty = false;
            Some((**draft).clone())
        } else {
            None
        };
        if let Some(d) = maybe_draft {
            self.enqueue_save_draft(d);
        }
    }
}

pub(super) fn draft_content_matches(
    a: &MailDraftRecord,
    a_body_plain: &str,
    b: &MailDraftRecord,
) -> bool {
    let atts_eq = a.attachments.len() == b.attachments.len()
        && a.attachments.iter().zip(b.attachments.iter()).all(|(x, y)| {
            x.id == y.id && x.filename == y.filename && x.size_bytes == y.size_bytes
        });
    a.account_id == b.account_id
        && a.alias_id == b.alias_id
        && a.from_name == b.from_name
        && a.from_address.trim() == b.from_address.trim()
        && a.to.trim() == b.to.trim()
        && a.cc.trim() == b.cc.trim()
        && a.subject.trim() == b.subject.trim()
        && a_body_plain == b.body_plain.as_str()
        && a.include_quoted == b.include_quoted
        && a.quoted.plain == b.quoted.plain
        && a.quoted.html == b.quoted.html
        && atts_eq
}

fn collect_missing_image_urls(
    blocks: &[DocBlock],
    already_requested: &std::collections::HashSet<String>,
    retry_failed: bool,
    out: &mut Vec<String>,
) {
    for block in blocks {
        match block {
            DocBlock::Image {
                source_url: Some(url),
                local_path: None,
                failed,
                ..
            } if !*failed || retry_failed => {
                if (retry_failed || !already_requested.contains(url)) && !out.contains(url) {
                    out.push(url.clone());
                }
            }
            DocBlock::Paragraph { spans, .. } | DocBlock::Heading { spans, .. } => {
                collect_missing_span_urls(spans, already_requested, retry_failed, out);
            }
            DocBlock::Table { headers, rows, .. } => {
                for cell in headers {
                    collect_missing_span_urls(cell, already_requested, retry_failed, out);
                }
                for row in rows {
                    for cell in row {
                        collect_missing_span_urls(cell, already_requested, retry_failed, out);
                    }
                }
            }
            DocBlock::Quote { blocks, .. } | DocBlock::Card { blocks, .. } => {
                collect_missing_image_urls(blocks, already_requested, retry_failed, out);
            }
            DocBlock::List { items, .. } => {
                for item in items {
                    collect_missing_image_urls(item, already_requested, retry_failed, out);
                }
            }
            DocBlock::Columns { cols } => {
                for col in cols {
                    collect_missing_image_urls(col, already_requested, retry_failed, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_missing_span_urls(
    spans: &[InlineSpan],
    already_requested: &std::collections::HashSet<String>,
    retry_failed: bool,
    out: &mut Vec<String>,
) {
    for s in spans {
        if let InlineSpan::InlineImage {
            source_url: Some(url),
            local_path: None,
            failed,
            ..
        } = s
            && (!*failed || retry_failed)
            && (retry_failed || !already_requested.contains(url))
            && !out.contains(url)
        {
            out.push(url.clone());
        }
    }
}

fn reconcile_thread_optimistic_unread(thread: &mut MailThreadRecord, desired_unread: bool) {
    thread.unread = desired_unread;
    if !desired_unread {
        for m in &mut thread.messages {
            m.unread = false;
        }
    } else if thread.messages_loaded
        && !thread.messages.iter().any(|m| m.unread)
        && let Some(last) = thread.messages.last_mut()
    {
        last.unread = true;
    }
}

fn doc_has_unresolved_cid(blocks: &[DocBlock], retry_failed: bool) -> bool {
    blocks.iter().any(|block| match block {
        DocBlock::Image {
            hash,
            local_path: None,
            failed,
            ..
        } if !*failed || retry_failed => hash.starts_with("cid:"),
        DocBlock::Paragraph { spans, .. } | DocBlock::Heading { spans, .. } => {
            spans_have_unresolved_cid(spans, retry_failed)
        }
        DocBlock::Table { headers, rows, .. } => {
            headers
                .iter()
                .any(|c| spans_have_unresolved_cid(c, retry_failed))
                || rows
                    .iter()
                    .any(|r| r.iter().any(|c| spans_have_unresolved_cid(c, retry_failed)))
        }
        DocBlock::Quote { blocks, .. } | DocBlock::Card { blocks, .. } => {
            doc_has_unresolved_cid(blocks, retry_failed)
        }
        DocBlock::List { items, .. } => items
            .iter()
            .any(|b| doc_has_unresolved_cid(b, retry_failed)),
        DocBlock::Columns { cols } => cols
            .iter()
            .any(|c| doc_has_unresolved_cid(c, retry_failed)),
        _ => false,
    })
}

fn spans_have_unresolved_cid(spans: &[InlineSpan], retry_failed: bool) -> bool {
    spans.iter().any(|s| {
        matches!(
            s,
            InlineSpan::InlineImage {
                hash,
                local_path: None,
                failed,
                ..
            } if hash.starts_with("cid:") && (!*failed || retry_failed)
        )
    })
}

fn percent_decode_uri_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_mailto_in_core(uri: &str) -> MailtoPayload {
    let rest = &uri[7..];
    let (to_raw, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut to = percent_decode_uri_component(to_raw);
    let mut cc = String::new();
    let mut subject = String::new();
    let mut body = String::new();
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let val = percent_decode_uri_component(v);
            match k.to_ascii_lowercase().as_str() {
                "to" if to.is_empty() => to = val,
                "to" => {
                    if !val.is_empty() {
                        to.push_str(", ");
                        to.push_str(&val);
                    }
                }
                "cc" => cc = val,
                "subject" => subject = val,
                "body" => body = val,
                _ => {}
            }
        }
    }
    MailtoPayload {
        to,
        cc,
        subject,
        body,
    }
}
