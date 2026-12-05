//! Isolated side effects and deterministic virtual clock for testability.
//!
//! Nothing inside `superapp-core` touches OS clipboards, disks, timers, or
//! networks directly. Every external interaction is emitted as an `Effect`
//! into an inspectable `EffectLog` so:
//! - Production shells execute effects against the OS cleanly.
//! - Users can always inspect, filter, copy, or retry every emitted effect in
//!   the dedicated **Effects** system panel (`system.effects`).
//! - Tests and headless runs verify effects deterministically.

use crate::agent_model::AgentSendPill;
use crate::calendar_model::{CalendarDraftRecord, RecurrenceScope, RsvpStatus};
use crate::files_model::{FileCardAttachmentMeta, FilesOpKind};
use crate::mail_model::{MailDraftRecord, MailFolder};
use crate::notes_model::NotesScope;
use crate::sync_model::SyncSecretHandle;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Effect {
    CopyToClipboard {
        label: String,
        text: String,
    },
    SendMail {
        to: String,
        subject: String,
        body: String,
    },
    ArchiveThreads {
        thread_ids: Vec<String>,
    },
    SyncWorkspace {
        service: String,
        detail: String,
    },
    QuitApp,
    // --- Real Mail Client Effects (executed by `superapp-mail` + host shells) ---
    MailMoveFolder {
        account_id: String,
        thread_ids: Vec<String>,
        folder: MailFolder,
    },
    MailSetFlags {
        account_id: String,
        thread_ids: Vec<String>,
        unread: Option<bool>,
        starred: Option<bool>,
    },
    MailPermanentDelete {
        account_id: String,
        thread_ids: Vec<String>,
    },
    MailSaveDraft {
        draft: Box<MailDraftRecord>,
    },
    MailDiscardDraft {
        account_id: String,
        draft_id: String,
        remote_draft_id: Option<String>,
    },
    MailQueueSend {
        draft: Box<MailDraftRecord>,
        delay_secs: u16,
    },
    MailCancelSend {
        draft_id: String,
    },
    MailSync {
        account_id: Option<String>,
    },
    MailUnsubscribe {
        account_id: String,
        thread_id: String,
        message_id: String,
        header_value: String,
        post_header: Option<String>,
    },
    MailDownloadAttachment {
        account_id: String,
        message_id: String,
        attachment_id: String,
        filename: String,
    },
    MailPrepareDraft {
        message_id: String,
        mode: String,
    },
    MailOpenOriginalHtml {
        message_id: String,
    },
    MailFetchImages {
        message_id: String,
        urls: Vec<String>,
    },
    MailLoadThread {
        thread_id: String,
    },
    MailEnsureDraftAttachments {
        draft_id: String,
    },
    MailAddFastmailAccount {
        token: String,
        display_name: String,
    },
    MailStartGmailOAuth {
        client_id: Option<String>,
        client_secret: Option<String>,
    },
    MailDisconnectAccount {
        account_id: String,
    },
    OpenUrl {
        url: String,
    },
    PickAttachment {
        panel_id: u64,
        draft_id: String,
    },
    // --- Live Agents Effects (executed by `superapp-agents` + host shells) ---
    AgentSendMessage {
        panel_id: u64,
        chat_id: Option<String>,
        model: String,
        text: String,
        pills: Vec<AgentSendPill>,
    },
    AgentStopRun {
        chat_id: String,
        run_id: String,
    },
    AgentRetryRun {
        chat_id: String,
    },
    AgentContinueRun {
        chat_id: String,
    },
    /// Explicit offline remote-origin takeover: writes remote stop signal on `remote_run_id`
    /// and starts a brand-new locally owned run in `chat_id` without mutating the remote run.
    AgentContinueHere {
        chat_id: String,
        remote_run_id: String,
    },
    AgentResolveApproval {
        chat_id: String,
        run_id: String,
        call_id: String,
        allow: bool,
    },
    AgentSetChatModel {
        chat_id: String,
        model: String,
    },
    AgentDeleteChats {
        chat_ids: Vec<String>,
    },
    AgentLoadChat {
        chat_id: String,
    },
    AgentSaveSettings {
        api_key: Option<String>,
        default_model: String,
        verify: bool,
    },
    AgentClearApiKey,
    AgentCoreActionResult {
        call_id: String,
        ok: bool,
        output_json: String,
        summary_label: String,
        /// When a `mail.create_draft` / `mail.update_draft` core action mutated a draft,
        /// `AgentEngine` persists it off the UI thread into `superapp.db` BEFORE resolving
        /// `core_waiters`, preserving `mail.send_draft` fingerprint ordering with zero UI-thread SQLite stalls!
        #[cfg_attr(feature = "serde", serde(default))]
        draft_to_persist: Option<Box<MailDraftRecord>>,
        /// Off-UI-thread Calendar draft persistence before resolving `core_waiters` so immediate
        /// `sql.query` / `calendar.commit_draft` always sees the exact latest local revision.
        #[cfg_attr(feature = "serde", serde(default))]
        calendar_draft_to_persist: Option<Box<CalendarDraftRecord>>,
        #[cfg_attr(feature = "serde", serde(default))]
        calendar_draft_to_discard: Option<String>,
    },
    // --- Live SQL Explorer Effects (executed asynchronously against read-only superapp.db) ---
    SqlLoadTablePage {
        panel_id: Option<u64>,
        request_id: u64,
        table_name: String,
        offset: usize,
        limit: usize,
        order_by: Option<String>,
        order_desc: bool,
        filter_text: String,
    },
    SqlLoadRowDetail {
        table_name: String,
        row_key: String,
        request_id: u64,
        locator: crate::apps::SqlRowLocator,
    },
    // --- Agent-Authored Custom Panels Effects (executed by `superapp-custom-panels`) ---
    CustomPanelEvent {
        panel_id: u64,
        slug: String,
        generation: u64,
        callback_id: u64,
        payload_json: String,
    },
    CustomPanelAction {
        panel_id: u64,
        slug: String,
        generation: u64,
        action_id: String,
        callback_id: u64,
        payload_json: String,
    },
    CustomPanelReload {
        slug: String,
        transient: bool,
    },
    CustomPanelSetEnabled {
        slug: String,
        enabled: bool,
    },
    CustomPanelRollback {
        slug: String,
        version: i64,
    },
    CustomPanelDelete {
        slug: String,
        delete_kv: bool,
    },
    CustomPanelAudit {
        slug: String,
        op: String,
        detail: String,
    },
    CustomPanelCoreActionResult {
        request_id: u64,
        ok: bool,
        output_json: String,
    },
    // --- E2EE Multi-Device Sync Effects (handle-only: ZERO raw secrets in Effect / EffectLog!) ---
    SyncNow,
    SyncCreateAccount {
        relay_url: String,
        relay_token_handle: Option<SyncSecretHandle>,
        device_name: String,
    },
    SyncPreviewJoin {
        token_handle: SyncSecretHandle,
    },
    SyncConfirmJoin {
        token_handle: SyncSecretHandle,
        upload_local_chats: bool,
        device_name: String,
    },
    SyncDisconnect,
    SyncSaveDeviceName {
        name: String,
    },
    /// Host reads credentials directly from OS Keychain/Keystore and copies with
    /// `.currentHostOnly` / `EXTRA_IS_SENSITIVE` + 60s auto-clear (zero secrets in Effect!).
    SyncCopyPairingToken,
    SyncRotateKey {
        retire_old_account: bool,
        rebase_clocks: bool,
    },
    SyncRetryQuarantined,
    SyncShareLocalChat {
        chat_id: String,
    },
    SyncImportRebaseBuffer,
    SyncDiscardRebaseBuffer,
    // --- Live Notes Effects (executed by `superapp-notes` + host shells) ---
    NotesCreate {
        note_id: String,
        body: String,
    },
    NotesLoad {
        note_id: String,
    },
    NotesSaveBody {
        note_id: String,
        body: String,
        seq: u64,
        base_revision: Option<String>,
    },
    NotesFlush {
        note_id: Option<String>,
        on_close: bool,
    },
    NotesUpdateConflict {
        note_id: String,
        body: String,
        seq: u64,
    },
    NotesDiscardConflict {
        note_id: String,
    },
    NotesTrash {
        note_ids: Vec<String>,
    },
    NotesRestore {
        note_ids: Vec<String>,
    },
    NotesPermanentDelete {
        note_ids: Vec<String>,
    },
    NotesEmptyTrash {
        note_ids: Vec<String>,
    },
    NotesSearch {
        scope: NotesScope,
        query: String,
        request_id: u64,
    },
    // --- Desktop Terminal Effects (local ephemeral PTY lifecycle, never synced) ---
    TerminalClear {
        session_id: String,
    },
    TerminalRestart {
        session_id: String,
        cwd: Option<String>,
    },
    TerminalClose {
        session_id: String,
    },
    // --- Shared Accounts Effects (Mail & Calendar Google OAuth / services) ---
    AccountStartGoogleOAuth {
        account_id: Option<String>,
        client_id: Option<String>,
        client_secret: Option<String>,
        enable_mail: bool,
        enable_calendar: bool,
    },
    AccountSetServices {
        account_id: String,
        mail_enabled: bool,
        calendar_enabled: bool,
    },
    AccountDisconnect {
        account_id: String,
        force_discard_pending: bool,
    },
    // --- Calendar Client Effects (executed by `superapp-calendar` + host shells) ---
    CalendarSync {
        account_id: Option<String>,
    },
    CalendarEnsureRange {
        start_date: String,
        end_date: String,
    },
    CalendarSetSourceVisible {
        source_id: String,
        visible: bool,
    },
    CalendarSaveDraft {
        draft: Box<CalendarDraftRecord>,
    },
    CalendarConvertDraftZone {
        draft_id: String,
        expected_revision: i64,
        from_zone: String,
        to_zone: String,
        start_local: String,
        end_local: String,
    },
    CalendarDiscardDraft {
        draft_id: String,
    },
    CalendarCommitDraft {
        draft_id: String,
        revision: i64,
    },
    CalendarQuickReschedule {
        event_id: String,
        etag: String,
        new_start: String,
        new_end: String,
        zone: String,
        scope: RecurrenceScope,
        notify: bool,
    },
    CalendarDeleteEvent {
        event_id: String,
        etag: String,
        scope: RecurrenceScope,
        notify: bool,
    },
    CalendarRespond {
        event_id: String,
        response: RsvpStatus,
    },
    CalendarRetryOp {
        op_id: String,
    },
    CalendarDismissDraftError {
        draft_id: String,
    },
    CalendarCheckAvailability {
        request_id: String,
        draft_id: String,
        account_id: String,
        date: String,
        window_start_min: u16,
        window_end_min: u16,
        duration_mins: u16,
        zone: String,
        guests: Vec<String>,
    },
    // --- RSS Reader Effects ---
    RssQueryArticles {
        filter: String,
        persist_filter: bool,
    },
    RssLoadArticle {
        article_id: String,
    },
    RssMarkSeen {
        article_ids: Vec<String>,
        seen: bool,
    },
    RssSubscribe {
        panel_id: Option<crate::panel::PanelId>,
        raw_url: String,
    },
    RssSetFeedsSubscribed {
        feed_ids: Vec<String>,
        subscribed: bool,
    },
    RssImportOpml {
        panel_id: Option<crate::panel::PanelId>,
        input: String,
    },
    RssRefresh {
        feed_ids: Option<Vec<String>>,
    },
    // --- Files Browser & Universal File Viewer Effects (executed by `superapp-files` + host shells) ---
    FilesListDir {
        panel_id: u64,
        request_id: u64,
        dir: String,
    },
    FilesLoadCard {
        panel_id: u64,
        request_id: u64,
        path: String,
        #[cfg_attr(feature = "serde", serde(default))]
        attachment_meta: Option<FileCardAttachmentMeta>,
        #[cfg_attr(feature = "serde", serde(default))]
        existing_fingerprint: Option<crate::files_model::FileFingerprint>,
    },
    FilesResolveGoTo {
        panel_id: u64,
        request_id: u64,
        input: String,
    },
    FilesClosePdfDoc {
        doc_id: u64,
    },
    FilesCompletePath {
        panel_id: u64,
        request_id: u64,
        input: String,
    },
    FilesRunOp {
        origin_panel_id: u64,
        origin_path: String,
        op: FilesOpKind,
    },
    FilesCancelRun {
        run_id: u64,
    },
    FilesUndo {
        origin_panel_id: u64,
    },
    FilesRedo {
        origin_panel_id: u64,
    },
    FilesOpenOs {
        path: String,
        #[cfg_attr(feature = "serde", serde(default))]
        is_attachment: bool,
    },
    FilesWatchDirs {
        dirs: Vec<String>,
    },
    FilesRequestStoragePermission,
    FilesMediaControl {
        panel_id: u64,
        media_id: u64,
        local_path: String,
        playing: bool,
        #[cfg_attr(feature = "serde", serde(default))]
        seek_ms: Option<u64>,
        #[cfg_attr(feature = "serde", serde(default))]
        release: bool,
    },
    FilesPdfCopyText {
        panel_id: u64,
        doc_id: u64,
        start_page: usize,
        start_glyph: usize,
        end_page: usize,
        end_glyph: usize,
    },
    FilesAttachPathsToDraft {
        panel_id: u64,
        draft_id: String,
        paths: Vec<String>,
    },
}

impl Effect {
    pub fn kind_code(&self) -> &'static str {
        match self {
            Effect::CopyToClipboard { .. } => "clipboard.copy",
            Effect::SendMail { .. } => "mail.send",
            Effect::ArchiveThreads { .. } => "mail.archive",
            Effect::SyncWorkspace { .. } => "system.sync",
            Effect::QuitApp => "system.quit",
            Effect::MailMoveFolder { .. } => "mail.move",
            Effect::MailSetFlags { .. } => "mail.flags",
            Effect::MailPermanentDelete { .. } => "mail.delete",
            Effect::MailSaveDraft { .. } => "mail.draft.save",
            Effect::MailDiscardDraft { .. } => "mail.draft.discard",
            Effect::MailQueueSend { .. } => "mail.send.queue",
            Effect::MailCancelSend { .. } => "mail.send.cancel",
            Effect::MailSync { .. } => "mail.sync",
            Effect::MailUnsubscribe { .. } => "mail.unsubscribe",
            Effect::MailDownloadAttachment { .. } => "mail.attachment.download",
            Effect::MailPrepareDraft { .. } => "mail.draft.prepare",
            Effect::MailOpenOriginalHtml { .. } => "mail.open_html",
            Effect::MailFetchImages { .. } => "mail.images.fetch",
            Effect::MailLoadThread { .. } => "mail.thread.load",
            Effect::MailEnsureDraftAttachments { .. } => "mail.draft.attachments",
            Effect::MailAddFastmailAccount { .. } => "mail.account.add_fastmail",
            Effect::MailStartGmailOAuth { .. } => "mail.account.add_gmail",
            Effect::MailDisconnectAccount { .. } => "mail.account.disconnect",
            Effect::OpenUrl { .. } => "system.open_url",
            Effect::PickAttachment { .. } => "mail.attachment.pick",
            Effect::AgentSendMessage { .. } => "agent.send",
            Effect::AgentStopRun { .. } => "agent.stop",
            Effect::AgentRetryRun { .. } => "agent.retry",
            Effect::AgentContinueRun { .. } => "agent.continue",
            Effect::AgentContinueHere { .. } => "agent.continue_here",
            Effect::AgentResolveApproval { .. } => "agent.approval",
            Effect::AgentSetChatModel { .. } => "agent.model",
            Effect::AgentDeleteChats { .. } => "agent.delete",
            Effect::AgentLoadChat { .. } => "agent.load",
            Effect::AgentSaveSettings { .. } => "agent.settings.save",
            Effect::AgentClearApiKey => "agent.settings.clear_key",
            Effect::AgentCoreActionResult { .. } => "agent.action.result",
            Effect::SqlLoadTablePage { .. } => "sql.page.load",
            Effect::SqlLoadRowDetail { .. } => "sql.row.load",
            Effect::CustomPanelEvent { .. } => "custom_panel.event",
            Effect::CustomPanelAction { .. } => "custom_panel.action",
            Effect::CustomPanelReload { .. } => "custom_panel.reload",
            Effect::CustomPanelSetEnabled { .. } => "custom_panel.set_enabled",
            Effect::CustomPanelRollback { .. } => "custom_panel.rollback",
            Effect::CustomPanelDelete { .. } => "custom_panel.delete",
            Effect::CustomPanelAudit { .. } => "custom_panel.audit",
            Effect::CustomPanelCoreActionResult { .. } => "custom_panel.core_action_result",
            Effect::SyncNow => "system.sync.now",
            Effect::SyncCreateAccount { .. }
            | Effect::SyncPreviewJoin { .. }
            | Effect::SyncConfirmJoin { .. }
            | Effect::SyncRotateKey { .. } => "system.sync.configure",
            Effect::SyncDisconnect => "system.sync.disconnect",
            Effect::SyncSaveDeviceName { .. } => "system.sync.device_name",
            Effect::SyncCopyPairingToken => "system.sync.copy_token",
            Effect::SyncRetryQuarantined => "system.sync.retry_quarantined",
            Effect::SyncShareLocalChat { .. } => "system.sync.share_chat",
            Effect::SyncImportRebaseBuffer => "system.sync.import_rebase_buffer",
            Effect::SyncDiscardRebaseBuffer => "system.sync.discard_rebase_buffer",
            Effect::NotesCreate { .. } => "notes.create",
            Effect::NotesLoad { .. } => "notes.load",
            Effect::NotesSaveBody { .. } => "notes.save",
            Effect::NotesFlush { .. } => "notes.flush",
            Effect::NotesUpdateConflict { .. } => "notes.update_conflict",
            Effect::NotesDiscardConflict { .. } => "notes.discard_conflict",
            Effect::NotesTrash { .. } => "notes.trash",
            Effect::NotesRestore { .. } => "notes.restore",
            Effect::NotesPermanentDelete { .. } => "notes.permanent_delete",
            Effect::NotesEmptyTrash { .. } => "notes.empty_trash",
            Effect::NotesSearch { .. } => "notes.search",
            Effect::TerminalClear { .. } => "terminal.clear",
            Effect::TerminalRestart { .. } => "terminal.restart",
            Effect::TerminalClose { .. } => "terminal.close",
            Effect::AccountStartGoogleOAuth { .. } => "accounts.google_oauth",
            Effect::AccountSetServices { .. } => "accounts.set_services",
            Effect::AccountDisconnect { .. } => "accounts.disconnect",
            Effect::CalendarSync { .. } => "calendar.sync",
            Effect::CalendarEnsureRange { .. } => "calendar.ensure_range",
            Effect::CalendarSetSourceVisible { .. } => "calendar.source.visible",
            Effect::CalendarSaveDraft { .. } => "calendar.draft.save",
            Effect::CalendarConvertDraftZone { .. } => "calendar.draft.convert_zone",
            Effect::CalendarDiscardDraft { .. } => "calendar.draft.discard",
            Effect::CalendarCommitDraft { .. } => "calendar.draft.commit",
            Effect::CalendarQuickReschedule { .. } => "calendar.event.reschedule",
            Effect::CalendarDeleteEvent { .. } => "calendar.event.delete",
            Effect::CalendarRespond { .. } => "calendar.event.rsvp",
            Effect::CalendarRetryOp { .. } => "calendar.op.retry",
            Effect::CalendarDismissDraftError { .. } => "calendar.draft.dismiss_error",
            Effect::CalendarCheckAvailability { .. } => "calendar.availability",
            Effect::RssQueryArticles { .. } => "rss.query",
            Effect::RssLoadArticle { .. } => "rss.article.load",
            Effect::RssMarkSeen { .. } => "rss.seen",
            Effect::RssSubscribe { .. } => "rss.subscribe",
            Effect::RssSetFeedsSubscribed { .. } => "rss.feeds.subscribed",
            Effect::RssImportOpml { .. } => "rss.import_opml",
            Effect::RssRefresh { .. } => "rss.refresh",
            Effect::FilesListDir { .. } => "files.list_dir",
            Effect::FilesLoadCard { .. } => "files.load_card",
            Effect::FilesResolveGoTo { .. } => "files.resolve_goto",
            Effect::FilesClosePdfDoc { .. } => "files.pdf.close",
            Effect::FilesCompletePath { .. } => "files.complete_path",
            Effect::FilesRunOp { .. } => "files.run_op",
            Effect::FilesCancelRun { .. } => "files.cancel_run",
            Effect::FilesUndo { .. } => "files.undo",
            Effect::FilesRedo { .. } => "files.redo",
            Effect::FilesOpenOs { .. } => "files.open",
            Effect::FilesWatchDirs { .. } => "files.watch",
            Effect::FilesRequestStoragePermission => "files.permission",
            Effect::FilesMediaControl { .. } => "files.media",
            Effect::FilesPdfCopyText { .. } => "files.pdf.copy",
            Effect::FilesAttachPathsToDraft { .. } => "files.attach_to_draft",
        }
    }

    pub fn category(&self) -> &'static str {
        match self {
            Effect::CopyToClipboard { .. } => "clipboard",
            Effect::SendMail { .. }
            | Effect::ArchiveThreads { .. }
            | Effect::MailMoveFolder { .. }
            | Effect::MailSetFlags { .. }
            | Effect::MailPermanentDelete { .. }
            | Effect::MailSaveDraft { .. }
            | Effect::MailDiscardDraft { .. }
            | Effect::MailQueueSend { .. }
            | Effect::MailCancelSend { .. }
            | Effect::MailSync { .. }
            | Effect::MailUnsubscribe { .. }
            | Effect::MailDownloadAttachment { .. }
            | Effect::MailPrepareDraft { .. }
            | Effect::MailOpenOriginalHtml { .. }
            | Effect::MailFetchImages { .. }
            | Effect::MailLoadThread { .. }
            | Effect::MailEnsureDraftAttachments { .. }
            | Effect::MailAddFastmailAccount { .. }
            | Effect::MailStartGmailOAuth { .. }
            | Effect::MailDisconnectAccount { .. }
            | Effect::PickAttachment { .. } => "mail",
            Effect::AgentSendMessage { .. }
            | Effect::AgentStopRun { .. }
            | Effect::AgentRetryRun { .. }
            | Effect::AgentContinueRun { .. }
            | Effect::AgentContinueHere { .. }
            | Effect::AgentResolveApproval { .. }
            | Effect::AgentSetChatModel { .. }
            | Effect::AgentDeleteChats { .. }
            | Effect::AgentLoadChat { .. }
            | Effect::AgentSaveSettings { .. }
            | Effect::AgentClearApiKey
            | Effect::AgentCoreActionResult { .. } => "agent",
            Effect::SyncWorkspace { .. }
            | Effect::QuitApp
            | Effect::OpenUrl { .. }
            | Effect::SqlLoadTablePage { .. }
            | Effect::SqlLoadRowDetail { .. }
            | Effect::SyncNow
            | Effect::SyncCreateAccount { .. }
            | Effect::SyncPreviewJoin { .. }
            | Effect::SyncConfirmJoin { .. }
            | Effect::SyncDisconnect
            | Effect::SyncSaveDeviceName { .. }
            | Effect::SyncCopyPairingToken
            | Effect::SyncRotateKey { .. }
            | Effect::SyncRetryQuarantined
            | Effect::SyncShareLocalChat { .. }
            | Effect::SyncImportRebaseBuffer
            | Effect::SyncDiscardRebaseBuffer
            | Effect::TerminalClear { .. }
            | Effect::TerminalRestart { .. }
            | Effect::TerminalClose { .. } => "system",
            Effect::CustomPanelEvent { .. }
            | Effect::CustomPanelAction { .. }
            | Effect::CustomPanelReload { .. }
            | Effect::CustomPanelSetEnabled { .. }
            | Effect::CustomPanelRollback { .. }
            | Effect::CustomPanelDelete { .. }
            | Effect::CustomPanelAudit { .. }
            | Effect::CustomPanelCoreActionResult { .. } => "custom_panel",
            Effect::NotesCreate { .. }
            | Effect::NotesLoad { .. }
            | Effect::NotesSaveBody { .. }
            | Effect::NotesFlush { .. }
            | Effect::NotesUpdateConflict { .. }
            | Effect::NotesDiscardConflict { .. }
            | Effect::NotesTrash { .. }
            | Effect::NotesRestore { .. }
            | Effect::NotesPermanentDelete { .. }
            | Effect::NotesEmptyTrash { .. }
            | Effect::NotesSearch { .. } => "notes",
            Effect::AccountStartGoogleOAuth { .. }
            | Effect::AccountSetServices { .. }
            | Effect::AccountDisconnect { .. } => "accounts",
            Effect::CalendarSync { .. }
            | Effect::CalendarEnsureRange { .. }
            | Effect::CalendarSetSourceVisible { .. }
            | Effect::CalendarSaveDraft { .. }
            | Effect::CalendarConvertDraftZone { .. }
            | Effect::CalendarDiscardDraft { .. }
            | Effect::CalendarCommitDraft { .. }
            | Effect::CalendarQuickReschedule { .. }
            | Effect::CalendarDeleteEvent { .. }
            | Effect::CalendarRespond { .. }
            | Effect::CalendarRetryOp { .. }
            | Effect::CalendarDismissDraftError { .. }
            | Effect::CalendarCheckAvailability { .. } => "calendar",
            Effect::RssQueryArticles { .. }
            | Effect::RssLoadArticle { .. }
            | Effect::RssMarkSeen { .. }
            | Effect::RssSubscribe { .. }
            | Effect::RssSetFeedsSubscribed { .. }
            | Effect::RssImportOpml { .. }
            | Effect::RssRefresh { .. } => "rss",
            Effect::FilesListDir { .. }
            | Effect::FilesLoadCard { .. }
            | Effect::FilesResolveGoTo { .. }
            | Effect::FilesClosePdfDoc { .. }
            | Effect::FilesCompletePath { .. }
            | Effect::FilesRunOp { .. }
            | Effect::FilesCancelRun { .. }
            | Effect::FilesUndo { .. }
            | Effect::FilesRedo { .. }
            | Effect::FilesOpenOs { .. }
            | Effect::FilesWatchDirs { .. }
            | Effect::FilesRequestStoragePermission
            | Effect::FilesMediaControl { .. }
            | Effect::FilesPdfCopyText { .. }
            | Effect::FilesAttachPathsToDraft { .. } => "files",
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Effect::CopyToClipboard { label, .. } => format!("Copy · {}", label),
            Effect::SendMail { to, subject, .. } => format!("Send mail → {} · {}", to, subject),
            Effect::ArchiveThreads { thread_ids } => {
                format!("Archive {} thread(s)", thread_ids.len())
            }
            Effect::SyncWorkspace { service, .. } => format!("Sync · {}", service),
            Effect::QuitApp => "Quit application".into(),
            Effect::MailMoveFolder {
                thread_ids, folder, ..
            } => format!("Move {} thread(s) → {}", thread_ids.len(), folder.title()),
            Effect::MailSetFlags { thread_ids, .. } => {
                format!("Update flags · {} thread(s)", thread_ids.len())
            }
            Effect::MailPermanentDelete { thread_ids, .. } => {
                format!("Delete permanently · {} thread(s)", thread_ids.len())
            }
            Effect::MailSaveDraft { draft } => format!("Sync draft · {}", draft.subject),
            Effect::MailDiscardDraft { draft_id, .. } => format!("Discard draft · {}", draft_id),
            Effect::MailQueueSend {
                draft, delay_secs, ..
            } => format!("Queue send ({delay_secs}s) → {}", draft.to),
            Effect::MailCancelSend { draft_id } => format!("Cancel send · {}", draft_id),
            Effect::MailSync { account_id } => match account_id {
                Some(id) => format!("Sync mail · {}", id),
                None => "Sync all mail accounts".into(),
            },
            Effect::MailUnsubscribe { thread_id, .. } => format!("Unsubscribe · {}", thread_id),
            Effect::MailDownloadAttachment { filename, .. } => format!("Download · {}", filename),
            Effect::MailPrepareDraft { mode, .. } => format!("Prepare {} draft", mode),
            Effect::MailOpenOriginalHtml { message_id } => {
                format!("Open original HTML · {}", message_id)
            }
            Effect::MailFetchImages { urls, .. } => format!("Fetch {} remote image(s)", urls.len()),
            Effect::MailLoadThread { thread_id } => format!("Load thread · {}", thread_id),
            Effect::MailEnsureDraftAttachments { draft_id } => {
                format!("Restore draft attachments · {}", draft_id)
            }
            Effect::MailAddFastmailAccount { display_name, .. } => {
                format!("Connect Fastmail · {}", display_name)
            }
            Effect::MailStartGmailOAuth { .. } => "Connect Gmail (OAuth2 PKCE)".into(),
            Effect::MailDisconnectAccount { account_id } => {
                format!("Disconnect account · {}", account_id)
            }
            Effect::OpenUrl { url } => format!("Open URL · {}", url),
            Effect::PickAttachment { draft_id, .. } => format!("Pick attachment · {}", draft_id),
            Effect::AgentSendMessage { model, pills, .. } => {
                if pills.is_empty() {
                    format!("Agent send · {}", model)
                } else {
                    format!("Agent send · {} (+{} context)", model, pills.len())
                }
            }
            Effect::AgentStopRun { run_id, .. } => format!("Stop agent run {}", short_id(run_id)),
            Effect::AgentRetryRun { chat_id } => format!("Retry agent chat {}", short_id(chat_id)),
            Effect::AgentContinueRun { chat_id } => {
                format!("Continue agent chat {}", short_id(chat_id))
            }
            Effect::AgentContinueHere { chat_id, .. } => {
                format!("Continue chat {} on this device", short_id(chat_id))
            }
            Effect::AgentResolveApproval { call_id, allow, .. } => format!(
                "{} agent action {}",
                if *allow { "Allow" } else { "Refuse" },
                short_id(call_id)
            ),
            Effect::AgentSetChatModel { chat_id, model } => {
                format!("Set chat {} model → {}", short_id(chat_id), model)
            }
            Effect::AgentDeleteChats { chat_ids } => {
                format!("Delete {} agent chat(s)", chat_ids.len())
            }
            Effect::AgentLoadChat { chat_id } => format!("Load agent chat {}", short_id(chat_id)),
            Effect::AgentSaveSettings { default_model, .. } => {
                format!("Save agent settings ({})", default_model)
            }
            Effect::AgentClearApiKey => "Clear Anthropic API key".into(),
            Effect::AgentCoreActionResult { summary_label, .. } => {
                format!("Agent action · {}", summary_label)
            }
            Effect::SqlLoadTablePage {
                table_name, offset, ..
            } => format!("Load SQL page · {} (offset {})", table_name, offset),
            Effect::SqlLoadRowDetail {
                table_name, row_key, ..
            } => format!("Load SQL row · {} ({})", table_name, row_key),
            Effect::CustomPanelEvent { slug, .. } => format!("Custom panel event · {slug}"),
            Effect::CustomPanelAction {
                slug, action_id, ..
            } => format!("Custom panel action · {slug}.{action_id}"),
            Effect::CustomPanelReload { slug, transient } => {
                if *transient {
                    format!("Reload transient panel · {slug}")
                } else {
                    format!("Reload custom panel · {slug}")
                }
            }
            Effect::CustomPanelSetEnabled { slug, enabled } => format!(
                "{} custom panel · {slug}",
                if *enabled { "Enable" } else { "Disable" }
            ),
            Effect::CustomPanelRollback { slug, version } => {
                format!("Rollback custom panel · {slug} → v{version}")
            }
            Effect::CustomPanelDelete { slug, .. } => format!("Delete custom panel · {slug}"),
            Effect::CustomPanelAudit { slug, op, .. } => format!("Custom panel {op} · {slug}"),
            Effect::CustomPanelCoreActionResult { request_id, ok, .. } => {
                format!("Custom panel core action #{request_id} (ok={ok})")
            }
            Effect::SyncNow => "Sync devices now".into(),
            Effect::SyncCreateAccount { relay_url, .. } => {
                format!("Create sync account · {}", relay_url)
            }
            Effect::SyncPreviewJoin { .. } => "Preview sync account".into(),
            Effect::SyncConfirmJoin {
                upload_local_chats, ..
            } => {
                if *upload_local_chats {
                    "Join sync account & upload chats".into()
                } else {
                    "Join sync account (download only)".into()
                }
            }
            Effect::SyncDisconnect => "Disconnect device sync".into(),
            Effect::SyncSaveDeviceName { name } => format!("Rename sync device · {}", name),
            Effect::SyncCopyPairingToken => "Copy pairing token".into(),
            Effect::SyncRotateKey { rebase_clocks, .. } => {
                if *rebase_clocks {
                    "Rotate sync key & rebase clocks".into()
                } else {
                    "Rotate sync key".into()
                }
            }
            Effect::SyncRetryQuarantined => "Retry quarantined sync batches".into(),
            Effect::SyncShareLocalChat { chat_id } => {
                format!("Share local chat {} to sync", short_id(chat_id))
            }
            Effect::SyncImportRebaseBuffer => "Import pre-rebase local edits".into(),
            Effect::SyncDiscardRebaseBuffer => "Discard pre-rebase local edits".into(),
            Effect::NotesCreate { .. } => "Create note".into(),
            Effect::NotesLoad { note_id } => format!("Load note {}", short_id(note_id)),
            Effect::NotesSaveBody { note_id, .. } => format!("Autosave note {}", short_id(note_id)),
            Effect::NotesFlush { note_id, .. } => match note_id {
                Some(id) => format!("Flush note {}", short_id(id)),
                None => "Flush all pending note edits".into(),
            },
            Effect::NotesUpdateConflict { note_id, .. } => {
                format!("Update conflicted draft {}", short_id(note_id))
            }
            Effect::NotesDiscardConflict { note_id } => {
                format!("Discard conflicted draft {}", short_id(note_id))
            }
            Effect::NotesTrash { note_ids } => format!("Move {} note(s) to Trash", note_ids.len()),
            Effect::NotesRestore { note_ids } => format!("Restore {} note(s)", note_ids.len()),
            Effect::NotesPermanentDelete { note_ids } => {
                format!("Delete {} note(s) forever", note_ids.len())
            }
            Effect::NotesEmptyTrash { note_ids } => {
                format!("Empty Notes Trash ({})", note_ids.len())
            }
            Effect::NotesSearch { query, .. } => format!("Search notes · {}", query),
            Effect::TerminalClear { session_id } => format!("Clear terminal ({session_id})"),
            Effect::TerminalRestart { session_id, .. } => {
                format!("Restart terminal shell ({session_id})")
            }
            Effect::TerminalClose { session_id } => format!("Close terminal ({session_id})"),
            Effect::AccountStartGoogleOAuth {
                account_id,
                enable_mail,
                enable_calendar,
                ..
            } => {
                let mut svcs = Vec::new();
                if *enable_mail {
                    svcs.push("Mail");
                }
                if *enable_calendar {
                    svcs.push("Calendar");
                }
                let svc_label = if svcs.is_empty() {
                    "Google".into()
                } else {
                    svcs.join(" + ")
                };
                match account_id {
                    Some(id) => format!("Reconnect Google ({svc_label}) · {id}"),
                    None => format!("Connect Google ({svc_label})"),
                }
            }
            Effect::AccountSetServices {
                account_id,
                mail_enabled,
                calendar_enabled,
            } => format!(
                "Update services · {account_id} (mail={mail_enabled}, cal={calendar_enabled})"
            ),
            Effect::AccountDisconnect { account_id, .. } => {
                format!("Disconnect account · {account_id}")
            }
            Effect::CalendarSync { account_id } => match account_id {
                Some(id) => format!("Sync calendar · {id}"),
                None => "Sync all calendars".into(),
            },
            Effect::CalendarEnsureRange {
                start_date,
                end_date,
            } => format!("Load calendar range · {start_date}..{end_date}"),
            Effect::CalendarSetSourceVisible { source_id, visible } => format!(
                "{} calendar · {}",
                if *visible { "Show" } else { "Hide" },
                short_id(source_id)
            ),
            Effect::CalendarSaveDraft { draft } => {
                format!("Save calendar draft · {}", draft.form.title)
            }
            Effect::CalendarConvertDraftZone {
                draft_id, to_zone, ..
            } => format!("Convert draft {} → {to_zone}", short_id(draft_id)),
            Effect::CalendarDiscardDraft { draft_id } => {
                format!("Discard calendar draft · {}", short_id(draft_id))
            }
            Effect::CalendarCommitDraft { draft_id, revision } => {
                format!("Save event to Google · {} (r{revision})", short_id(draft_id))
            }
            Effect::CalendarQuickReschedule {
                event_id,
                new_start,
                ..
            } => format!("Reschedule {} → {}", short_id(event_id), new_start),
            Effect::CalendarDeleteEvent { event_id, scope, .. } => {
                format!("Delete event {} ({})", short_id(event_id), scope.label())
            }
            Effect::CalendarRespond { event_id, response } => {
                format!("RSVP {} → {}", short_id(event_id), response.short_label())
            }
            Effect::CalendarRetryOp { op_id } => {
                format!("Retry calendar op · {}", short_id(op_id))
            }
            Effect::CalendarDismissDraftError { draft_id } => {
                format!("Dismiss calendar error · {}", short_id(draft_id))
            }
            Effect::CalendarCheckAvailability { date, guests, .. } => {
                format!("Check availability · {} ({} guest(s))", date, guests.len())
            }
            Effect::RssQueryArticles { filter, .. } => {
                if filter.is_empty() {
                    "Query RSS archive".into()
                } else {
                    format!("Query RSS · {filter}")
                }
            }
            Effect::RssLoadArticle { article_id, .. } => {
                format!("Load RSS article {}", short_id(article_id))
            }
            Effect::RssMarkSeen { article_ids, seen } => format!(
                "Mark {} RSS article(s) {}",
                article_ids.len(),
                if *seen { "seen" } else { "unseen" }
            ),
            Effect::RssSubscribe { raw_url, .. } => format!("Subscribe RSS · {raw_url}"),
            Effect::RssSetFeedsSubscribed {
                feed_ids,
                subscribed,
            } => format!(
                "{} {} RSS feed(s)",
                if *subscribed { "Restore" } else { "Unsubscribe" },
                feed_ids.len()
            ),
            Effect::RssImportOpml { .. } => "Import RSS OPML".into(),
            Effect::RssRefresh { feed_ids } => match feed_ids {
                Some(ids) => format!("Refresh {} RSS feed(s)", ids.len()),
                None => "Refresh all RSS feeds".into(),
            },
            Effect::FilesListDir { dir, .. } => format!("List folder · {dir}"),
            Effect::FilesLoadCard { path, .. } => format!("Inspect file · {path}"),
            Effect::FilesResolveGoTo { input, .. } => format!("Resolve path · {input}"),
            Effect::FilesClosePdfDoc { doc_id } => format!("Close PDF doc #{doc_id}"),
            Effect::FilesCompletePath { input, .. } => format!("Complete path · {input}"),
            Effect::FilesRunOp { op, .. } => match op {
                FilesOpKind::MakeDir { name, .. } => format!("Create folder · {name}"),
                FilesOpKind::Rename { new_name, .. } => format!("Rename → {new_name}"),
                FilesOpKind::Copy { sources, dest_dir } => {
                    format!("Copy {} item(s) → {dest_dir}", sources.len())
                }
                FilesOpKind::Move { sources, dest_dir } => {
                    format!("Move {} item(s) → {dest_dir}", sources.len())
                }
                FilesOpKind::Delete { paths, confirmed_permanent } => {
                    if *confirmed_permanent {
                        format!("Delete permanently · {} item(s)", paths.len())
                    } else {
                        format!("Move to Trash · {} item(s)", paths.len())
                    }
                }
            },
            Effect::FilesCancelRun { run_id } => format!("Cancel files run #{run_id}"),
            Effect::FilesUndo { .. } => "Undo files operation".into(),
            Effect::FilesRedo { .. } => "Redo files operation".into(),
            Effect::FilesOpenOs { path, .. } => format!("Open with OS · {path}"),
            Effect::FilesWatchDirs { dirs } => format!("Watch {} folder(s)", dirs.len()),
            Effect::FilesRequestStoragePermission => "Request All Files Access (Android)".into(),
            Effect::FilesMediaControl { playing, .. } => {
                if *playing { "Play media".into() } else { "Pause media".into() }
            }
            Effect::FilesPdfCopyText { .. } => "Copy PDF text selection".into(),
            Effect::FilesAttachPathsToDraft { paths, .. } => {
                format!("Attach {} file(s) to draft", paths.len())
            }
        }
    }

    pub fn subtitle(&self) -> String {
        match self {
            Effect::CopyToClipboard { text, .. } => {
                let first = text.lines().next().unwrap_or("");
                let clipped: String = first.chars().take(72).collect();
                format!("{} ({} chars)", clipped, text.chars().count())
            }
            Effect::SendMail { body, .. } => {
                let first = body.lines().next().unwrap_or("");
                first.chars().take(80).collect()
            }
            Effect::ArchiveThreads { thread_ids }
            | Effect::MailMoveFolder { thread_ids, .. }
            | Effect::MailSetFlags { thread_ids, .. }
            | Effect::MailPermanentDelete { thread_ids, .. } => thread_ids.join(", "),
            Effect::SyncWorkspace { detail, .. } => detail.clone(),
            Effect::QuitApp => "Terminate desktop process".into(),
            Effect::MailSaveDraft { draft } => format!("to={} · {}", draft.to, draft.subject),
            Effect::MailDiscardDraft { account_id, .. } => format!("account={}", account_id),
            Effect::MailQueueSend { draft, .. } => format!("{} · {}", draft.subject, draft.from_address),
            Effect::MailCancelSend { draft_id } => format!("Reopened draft {}", draft_id),
            Effect::MailSync { .. } => "Incremental Gmail / JMAP sync".into(),
            Effect::MailUnsubscribe { header_value, .. } => {
                header_value.chars().take(80).collect()
            }
            Effect::MailDownloadAttachment { message_id, .. } => {
                format!("message={}", message_id)
            }
            Effect::MailPrepareDraft { message_id, mode } => {
                format!("mode={} · message={}", mode, message_id)
            }
            Effect::MailOpenOriginalHtml { message_id } => {
                format!("Sanitized HTML + inline cid for {}", message_id)
            }
            Effect::MailFetchImages { message_id, .. } => format!("message={}", message_id),
            Effect::MailLoadThread { thread_id } => format!("thread={}", thread_id),
            Effect::MailEnsureDraftAttachments { draft_id } => format!("draft={}", draft_id),
            Effect::MailAddFastmailAccount { .. } => "Fastmail JMAP API token".into(),
            Effect::MailStartGmailOAuth { .. } => "Google OAuth 2.0 PKCE browser flow".into(),
            Effect::MailDisconnectAccount { account_id } => account_id.clone(),
            Effect::OpenUrl { url } => url.chars().take(80).collect(),
            Effect::PickAttachment { draft_id, .. } => format!("Attach file to {}", draft_id),
            Effect::AgentSendMessage { text, .. } => {
                text.lines().next().unwrap_or("").chars().take(80).collect()
            }
            Effect::AgentStopRun { chat_id, .. } => format!("chat={}", short_id(chat_id)),
            Effect::AgentRetryRun { chat_id }
            | Effect::AgentContinueRun { chat_id }
            | Effect::AgentContinueHere { chat_id, .. } => {
                format!("chat={}", short_id(chat_id))
            }
            Effect::AgentResolveApproval { chat_id, run_id, .. } => {
                format!("chat={} · run={}", short_id(chat_id), short_id(run_id))
            }
            Effect::AgentSetChatModel { model, .. } => model.clone(),
            Effect::AgentDeleteChats { chat_ids } => format!("{} chat(s)", chat_ids.len()),
            Effect::AgentLoadChat { chat_id } => format!("chat={}", short_id(chat_id)),
            Effect::AgentSaveSettings { verify, .. } => {
                if *verify {
                    "Keychain + verify with Anthropic API".into()
                } else {
                    "Keychain + default model".into()
                }
            }
            Effect::AgentClearApiKey => "Remove key from Keychain/Keystore".into(),
            Effect::AgentCoreActionResult { call_id, ok, .. } => {
                format!("call={} · ok={}", short_id(call_id), ok)
            }
            Effect::SqlLoadTablePage {
                offset,
                limit,
                filter_text,
                ..
            } => {
                if filter_text.is_empty() {
                    format!("offset={} · limit={}", offset, limit)
                } else {
                    format!("filter={} · offset={}", filter_text, offset)
                }
            }
            Effect::SqlLoadRowDetail {
                table_name,
                locator,
                ..
            } => format!("table={} · {}", table_name, locator.display_label()),
            Effect::CustomPanelEvent {
                panel_id,
                callback_id,
                ..
            } => format!("panel={panel_id} · cb={callback_id}"),
            Effect::CustomPanelAction {
                panel_id,
                action_id,
                ..
            } => format!("panel={panel_id} · action={action_id}"),
            Effect::CustomPanelReload { slug, transient } => {
                if *transient {
                    format!("Hot-reload custom.transient.{slug}")
                } else {
                    format!("Hot-reload custom.{slug}")
                }
            }
            Effect::CustomPanelSetEnabled { slug, enabled } => {
                format!("custom.{slug} enabled={enabled}")
            }
            Effect::CustomPanelRollback { slug, version } => {
                format!("Restore custom.{slug} v{version}")
            }
            Effect::CustomPanelDelete { slug, delete_kv } => {
                format!("custom.{slug} (delete_kv={delete_kv})")
            }
            Effect::CustomPanelAudit { detail, .. } => detail.chars().take(80).collect(),
            Effect::CustomPanelCoreActionResult { request_id, .. } => {
                format!("request={request_id}")
            }
            Effect::SyncNow => "Pull & push encrypted sync batches".into(),
            Effect::SyncCreateAccount { device_name, .. } => {
                format!("device={}", device_name)
            }
            Effect::SyncPreviewJoin { .. } => "Read-only keycheck & paired device verification".into(),
            Effect::SyncConfirmJoin { device_name, .. } => format!("device={}", device_name),
            Effect::SyncDisconnect => "Preserves local database".into(),
            Effect::SyncSaveDeviceName { name } => name.clone(),
            Effect::SyncCopyPairingToken => "Concealed local-only clipboard (60s auto-clear)".into(),
            Effect::SyncRotateKey {
                retire_old_account, ..
            } => {
                if *retire_old_account {
                    "Generate new master key & retire old relay log".into()
                } else {
                    "Generate new master key".into()
                }
            }
            Effect::SyncRetryQuarantined => "Replay deferred & quarantined batches".into(),
            Effect::SyncShareLocalChat { chat_id } => format!("chat={}", short_id(chat_id)),
            Effect::SyncImportRebaseBuffer => "Re-apply buffered local edits with fresh clocks".into(),
            Effect::SyncDiscardRebaseBuffer => "Drop buffered pre-rebase local edits".into(),
            Effect::NotesCreate { body, .. } => crate::notes_model::derive_note_title(body),
            Effect::NotesLoad { note_id } => format!("note={}", short_id(note_id)),
            Effect::NotesSaveBody { body, seq, .. } => format!("seq={seq} · {} bytes", body.len()),
            Effect::NotesFlush { .. } => "Persist queued debounced writes".into(),
            Effect::NotesUpdateConflict { body, .. } => {
                format!("Retain conflicted edits ({} bytes)", body.len())
            }
            Effect::NotesDiscardConflict { .. } => "Discard local conflicted buffer".into(),
            Effect::NotesTrash { note_ids }
            | Effect::NotesRestore { note_ids }
            | Effect::NotesPermanentDelete { note_ids } => format!("{} note(s)", note_ids.len()),
            Effect::NotesEmptyTrash { note_ids } => {
                format!("Permanently scrub {} trashed note(s)", note_ids.len())
            }
            Effect::NotesSearch { scope, .. } => format!("scope={}", scope.arg()),
            Effect::TerminalClear { session_id } => {
                format!("Clear scrollback & active screen · {session_id}")
            }
            Effect::TerminalRestart { cwd, .. } => format!(
                "Spawn fresh login shell · {}",
                cwd.as_deref().unwrap_or("~")
            ),
            Effect::TerminalClose { session_id } => {
                format!("Terminate & reap PTY session · {session_id}")
            }
            Effect::AccountStartGoogleOAuth { .. } => {
                "Google OAuth 2.0 PKCE union-scope consent".into()
            }
            Effect::AccountSetServices { account_id, .. } => account_id.clone(),
            Effect::AccountDisconnect {
                account_id,
                force_discard_pending,
            } => format!("{account_id} (force={force_discard_pending})"),
            Effect::CalendarSync { .. } => "Google Calendar v3 window refresh".into(),
            Effect::CalendarEnsureRange {
                start_date,
                end_date,
            } => format!("{start_date} to {end_date}"),
            Effect::CalendarSetSourceVisible { source_id, .. } => source_id.clone(),
            Effect::CalendarSaveDraft { draft } => {
                format!("{} · {}–{}", draft.form.zone, draft.form.start, draft.form.end)
            }
            Effect::CalendarConvertDraftZone {
                from_zone, to_zone, ..
            } => format!("{from_zone} → {to_zone}"),
            Effect::CalendarDiscardDraft { draft_id } => draft_id.clone(),
            Effect::CalendarCommitDraft { draft_id, revision } => {
                format!("draft={} · rev={revision}", short_id(draft_id))
            }
            Effect::CalendarQuickReschedule {
                new_start, new_end, ..
            } => format!("{new_start} → {new_end}"),
            Effect::CalendarDeleteEvent { scope, notify, .. } => {
                format!("scope={} · notify={notify}", scope.as_str())
            }
            Effect::CalendarRespond { response, .. } => response.as_str().to_string(),
            Effect::CalendarRetryOp { op_id } => op_id.clone(),
            Effect::CalendarDismissDraftError { draft_id } => draft_id.clone(),
            Effect::CalendarCheckAvailability {
                date,
                duration_mins,
                zone,
                ..
            } => format!("{date} · {duration_mins}m ({zone})"),
            Effect::RssQueryArticles {
                filter,
                persist_filter,
            } => format!("filter={filter} persist={persist_filter}"),
            Effect::RssLoadArticle { article_id } => format!("article={}", short_id(article_id)),
            Effect::RssMarkSeen { article_ids, .. } => article_ids
                .iter()
                .take(4)
                .map(|id| short_id(id))
                .collect::<Vec<_>>()
                .join(", "),
            Effect::RssSubscribe { raw_url, .. } => raw_url.clone(),
            Effect::RssSetFeedsSubscribed { feed_ids, .. } => feed_ids
                .iter()
                .take(4)
                .map(|id| short_id(id))
                .collect::<Vec<_>>()
                .join(", "),
            Effect::RssImportOpml { input, .. } => {
                let trimmed = input.trim();
                if trimmed.starts_with('<') {
                    format!("pasted XML ({} bytes)", trimmed.len())
                } else {
                    trimmed.chars().take(72).collect()
                }
            }
            Effect::RssRefresh { .. } => "Sequential conditional HTTP refresh".into(),
            Effect::FilesListDir { dir, .. } => dir.clone(),
            Effect::FilesLoadCard { path, .. } => path.clone(),
            Effect::FilesResolveGoTo { input, .. } => input.clone(),
            Effect::FilesClosePdfDoc { doc_id } => format!("doc_id={doc_id}"),
            Effect::FilesCompletePath { input, .. } => input.clone(),
            Effect::FilesRunOp { origin_path, .. } => origin_path.clone(),
            Effect::FilesCancelRun { run_id } => format!("run_id={run_id}"),
            Effect::FilesUndo { origin_panel_id } => format!("panel={origin_panel_id}"),
            Effect::FilesRedo { origin_panel_id } => format!("panel={origin_panel_id}"),
            Effect::FilesOpenOs { path, is_attachment } => {
                if *is_attachment { format!("attachment · {path}") } else { path.clone() }
            }
            Effect::FilesWatchDirs { dirs } => dirs.join(", "),
            Effect::FilesRequestStoragePermission => "MANAGE_EXTERNAL_STORAGE".into(),
            Effect::FilesMediaControl { local_path, .. } => local_path.clone(),
            Effect::FilesPdfCopyText { start_page, end_page, .. } => {
                format!("pages {}..={}", start_page + 1, end_page + 1)
            }
            Effect::FilesAttachPathsToDraft { draft_id, paths, .. } => {
                format!("draft={draft_id} · {}", paths.join(", "))
            }
        }
    }

    pub fn payload_text(&self) -> String {
        match self {
            Effect::CopyToClipboard { label, text } => {
                format!(
                    "kind: clipboard.copy\nlabel: {}\nbytes: {}\n\n{}",
                    label,
                    text.len(),
                    text
                )
            }
            Effect::SendMail { to, subject, body } => {
                format!("kind: mail.send\nto: {}\nsubject: {}\n\n{}", to, subject, body)
            }
            Effect::ArchiveThreads { thread_ids } => {
                format!("kind: mail.archive\nthreads:\n- {}", thread_ids.join("\n- "))
            }
            Effect::SyncWorkspace { service, detail } => {
                format!("kind: system.sync\nservice: {}\ndetail: {}", service, detail)
            }
            Effect::QuitApp => "kind: system.quit".into(),
            Effect::MailMoveFolder {
                account_id,
                thread_ids,
                folder,
            } => format!(
                "kind: mail.move\naccount: {}\nfolder: {}\nthreads:\n- {}",
                account_id,
                folder.as_str(),
                thread_ids.join("\n- ")
            ),
            Effect::MailSetFlags {
                account_id,
                thread_ids,
                unread,
                starred,
            } => format!(
                "kind: mail.flags\naccount: {}\nunread: {:?}\nstarred: {:?}\nthreads:\n- {}",
                account_id,
                unread,
                starred,
                thread_ids.join("\n- ")
            ),
            Effect::MailPermanentDelete {
                account_id,
                thread_ids,
            } => format!(
                "kind: mail.delete\naccount: {}\nthreads:\n- {}",
                account_id,
                thread_ids.join("\n- ")
            ),
            Effect::MailSaveDraft { draft } => format!(
                "kind: mail.draft.save\ndraft_id: {}\nfrom: {}\nto: {}\ncc: {}\nsubject: {}",
                draft.id, draft.from_address, draft.to, draft.cc, draft.subject
            ),
            Effect::MailDiscardDraft {
                account_id,
                draft_id,
                remote_draft_id,
            } => format!(
                "kind: mail.draft.discard\naccount: {}\ndraft_id: {}\nremote_draft_id: {:?}",
                account_id, draft_id, remote_draft_id
            ),
            Effect::MailQueueSend { draft, delay_secs } => format!(
                "kind: mail.send.queue\ndelay_secs: {}\nfrom: {}\nto: {}\ncc: {}\nsubject: {}\nrich_quote: {}",
                delay_secs,
                draft.from_address,
                draft.to,
                draft.cc,
                draft.subject,
                draft.has_rich_quote()
            ),
            Effect::MailCancelSend { draft_id } => {
                format!("kind: mail.send.cancel\ndraft_id: {}", draft_id)
            }
            Effect::MailSync { account_id } => {
                format!("kind: mail.sync\naccount: {:?}", account_id)
            }
            Effect::MailUnsubscribe {
                account_id,
                thread_id,
                message_id,
                header_value,
                post_header,
            } => format!(
                "kind: mail.unsubscribe\naccount: {}\nthread: {}\nmessage: {}\nheader: {}\npost: {:?}",
                account_id, thread_id, message_id, header_value, post_header
            ),
            Effect::MailDownloadAttachment {
                account_id,
                message_id,
                attachment_id,
                filename,
            } => format!(
                "kind: mail.attachment.download\naccount: {}\nmessage: {}\nattachment: {}\nfilename: {}",
                account_id, message_id, attachment_id, filename
            ),
            Effect::MailPrepareDraft { message_id, mode } => format!(
                "kind: mail.draft.prepare\nmode: {}\nmessage: {}",
                mode, message_id
            ),
            Effect::MailOpenOriginalHtml { message_id } => {
                format!("kind: mail.open_html\nmessage: {}", message_id)
            }
            Effect::MailFetchImages { message_id, urls } => format!(
                "kind: mail.images.fetch\nmessage: {}\ncount: {}",
                message_id,
                urls.len()
            ),
            Effect::MailLoadThread { thread_id } => {
                format!("kind: mail.thread.load\nthread: {}", thread_id)
            }
            Effect::MailEnsureDraftAttachments { draft_id } => {
                format!("kind: mail.draft.attachments\ndraft: {}", draft_id)
            }
            Effect::MailAddFastmailAccount { display_name, .. } => {
                format!("kind: mail.account.add_fastmail\nname: {}\ntoken: [redacted]", display_name)
            }
            Effect::MailStartGmailOAuth {
                client_id,
                client_secret,
            } => {
                let mut out = String::from("kind: mail.account.add_gmail");
                if let Some(cid) = client_id {
                    out.push_str(&format!("\nclient_id: {}", cid));
                }
                if client_secret.is_some() {
                    out.push_str("\nclient_secret: [redacted]");
                }
                out
            }
            Effect::MailDisconnectAccount { account_id } => {
                format!("kind: mail.account.disconnect\naccount: {}", account_id)
            }
            Effect::OpenUrl { url } => format!("kind: system.open_url\nurl: {}", url),
            Effect::PickAttachment { panel_id, draft_id } => {
                format!("kind: mail.attachment.pick\npanel: {}\ndraft: {}", panel_id, draft_id)
            }
            Effect::AgentSendMessage {
                panel_id,
                chat_id,
                model,
                text,
                pills,
            } => format!(
                "kind: agent.send\npanel: {}\nchat_id: {:?}\nmodel: {}\npills: {}\n\n{}",
                panel_id,
                chat_id,
                model,
                pills.len(),
                text
            ),
            Effect::AgentStopRun { chat_id, run_id } => {
                format!("kind: agent.stop\nchat_id: {}\nrun_id: {}", chat_id, run_id)
            }
            Effect::AgentRetryRun { chat_id } => {
                format!("kind: agent.retry\nchat_id: {}", chat_id)
            }
            Effect::AgentContinueRun { chat_id } => {
                format!("kind: agent.continue\nchat_id: {}", chat_id)
            }
            Effect::AgentContinueHere {
                chat_id,
                remote_run_id,
            } => {
                format!(
                    "kind: agent.continue_here\nchat_id: {}\nremote_run_id: {}",
                    chat_id, remote_run_id
                )
            }
            Effect::AgentResolveApproval {
                chat_id,
                run_id,
                call_id,
                allow,
            } => format!(
                "kind: agent.approval\nchat_id: {}\nrun_id: {}\ncall_id: {}\nallow: {}",
                chat_id, run_id, call_id, allow
            ),
            Effect::AgentSetChatModel { chat_id, model } => {
                format!("kind: agent.model\nchat_id: {}\nmodel: {}", chat_id, model)
            }
            Effect::AgentDeleteChats { chat_ids } => {
                format!("kind: agent.delete\nchats: {:?}", chat_ids)
            }
            Effect::AgentLoadChat { chat_id } => {
                format!("kind: agent.load\nchat_id: {}", chat_id)
            }
            Effect::AgentSaveSettings {
                api_key,
                default_model,
                verify,
            } => format!(
                "kind: agent.settings.save\napi_key: {}\ndefault_model: {}\nverify: {}",
                if api_key.is_some() { "[redacted]" } else { "(unchanged)" },
                default_model,
                verify
            ),
            Effect::AgentClearApiKey => "kind: agent.settings.clear_key".into(),
            Effect::AgentCoreActionResult {
                call_id,
                ok,
                summary_label,
                ..
            } => format!(
                "kind: agent.action.result\ncall_id: {}\nok: {}\nsummary: {}",
                call_id, ok, summary_label
            ),
            Effect::SqlLoadTablePage {
                panel_id,
                request_id,
                table_name,
                offset,
                limit,
                order_by,
                order_desc,
                filter_text,
            } => format!(
                "kind: sql.page.load\npanel_id: {:?}\nrequest_id: {}\ntable: {}\noffset: {}\nlimit: {}\norder_by: {:?}\norder_desc: {}\nfilter: {}",
                panel_id, request_id, table_name, offset, limit, order_by, order_desc, filter_text
            ),
            Effect::SqlLoadRowDetail {
                table_name,
                row_key,
                request_id,
                locator,
            } => format!(
                "kind: sql.row.load\ntable: {}\nrow_key: {}\nrequest_id: {}\nlocator: {:?}",
                table_name, row_key, request_id, locator
            ),
            Effect::CustomPanelEvent {
                panel_id,
                slug,
                generation,
                callback_id,
                payload_json,
            } => format!(
                "kind: custom_panel.event\npanel_id: {panel_id}\nslug: {slug}\ngeneration: {generation}\ncallback_id: {callback_id}\npayload: {payload_json}"
            ),
            Effect::CustomPanelAction {
                panel_id,
                slug,
                generation,
                action_id,
                callback_id,
                payload_json,
            } => format!(
                "kind: custom_panel.action\npanel_id: {panel_id}\nslug: {slug}\ngeneration: {generation}\naction_id: {action_id}\ncallback_id: {callback_id}\npayload: {payload_json}"
            ),
            Effect::CustomPanelReload { slug, transient } => {
                format!("kind: custom_panel.reload\nslug: {slug}\ntransient: {transient}")
            }
            Effect::CustomPanelSetEnabled { slug, enabled } => {
                format!("kind: custom_panel.set_enabled\nslug: {slug}\nenabled: {enabled}")
            }
            Effect::CustomPanelRollback { slug, version } => {
                format!("kind: custom_panel.rollback\nslug: {slug}\nversion: {version}")
            }
            Effect::CustomPanelDelete { slug, delete_kv } => {
                format!("kind: custom_panel.delete\nslug: {slug}\ndelete_kv: {delete_kv}")
            }
            Effect::CustomPanelAudit { slug, op, detail } => {
                format!("kind: custom_panel.audit\nslug: {slug}\nop: {op}\ndetail: {detail}")
            }
            Effect::CustomPanelCoreActionResult {
                request_id,
                ok,
                output_json,
            } => format!(
                "kind: custom_panel.core_action_result\nrequest_id: {request_id}\nok: {ok}\noutput: {output_json}"
            ),
            Effect::SyncNow => "kind: system.sync.now".into(),
            Effect::SyncCreateAccount {
                relay_url,
                device_name,
                ..
            } => format!(
                "kind: system.sync.configure\naction: create\nrelay_url: {}\ndevice_name: {}\ntoken: [redacted]",
                relay_url, device_name
            ),
            Effect::SyncPreviewJoin { .. } => {
                "kind: system.sync.configure\naction: preview_join\ntoken: [redacted]".into()
            }
            Effect::SyncConfirmJoin {
                upload_local_chats,
                device_name,
                ..
            } => format!(
                "kind: system.sync.configure\naction: confirm_join\nupload_local_chats: {}\ndevice_name: {}\ntoken: [redacted]",
                upload_local_chats, device_name
            ),
            Effect::SyncDisconnect => "kind: system.sync.disconnect".into(),
            Effect::SyncSaveDeviceName { name } => {
                format!("kind: system.sync.device_name\nname: {}", name)
            }
            Effect::SyncCopyPairingToken => {
                "kind: system.sync.copy_token\ntoken: [redacted]".into()
            }
            Effect::SyncRotateKey {
                retire_old_account,
                rebase_clocks,
            } => format!(
                "kind: system.sync.configure\naction: rotate_key\nretire_old_account: {}\nrebase_clocks: {}",
                retire_old_account, rebase_clocks
            ),
            Effect::SyncRetryQuarantined => "kind: system.sync.retry_quarantined".into(),
            Effect::SyncShareLocalChat { chat_id } => {
                format!("kind: system.sync.share_chat\nchat_id: {}", chat_id)
            }
            Effect::SyncImportRebaseBuffer => "kind: system.sync.import_rebase_buffer".into(),
            Effect::SyncDiscardRebaseBuffer => "kind: system.sync.discard_rebase_buffer".into(),
            Effect::NotesCreate { note_id, body } => format!(
                "kind: notes.create\nnote_id: {note_id}\nbytes: {}\ntitle: {}",
                body.len(),
                crate::notes_model::derive_note_title(body)
            ),
            Effect::NotesLoad { note_id } => format!("kind: notes.load\nnote_id: {note_id}"),
            Effect::NotesSaveBody {
                note_id,
                body,
                seq,
                ..
            } => format!(
                "kind: notes.save\nnote_id: {note_id}\nseq: {seq}\nbytes: {}",
                body.len()
            ),
            Effect::NotesFlush { note_id, on_close } => {
                format!("kind: notes.flush\nnote_id: {note_id:?}\non_close: {on_close}")
            }
            Effect::NotesUpdateConflict { note_id, body, seq } => {
                format!(
                    "kind: notes.update_conflict\nnote_id: {note_id}\nseq: {seq}\nbytes: {}",
                    body.len()
                )
            }
            Effect::NotesDiscardConflict { note_id } => {
                format!("kind: notes.discard_conflict\nnote_id: {note_id}")
            }
            Effect::NotesTrash { note_ids } => {
                format!("kind: notes.trash\nnotes:\n- {}", note_ids.join("\n- "))
            }
            Effect::NotesRestore { note_ids } => {
                format!("kind: notes.restore\nnotes:\n- {}", note_ids.join("\n- "))
            }
            Effect::NotesPermanentDelete { note_ids } => format!(
                "kind: notes.permanent_delete\nnotes:\n- {}",
                note_ids.join("\n- ")
            ),
            Effect::NotesEmptyTrash { note_ids } => format!(
                "kind: notes.empty_trash\nnotes:\n- {}",
                note_ids.join("\n- ")
            ),
            Effect::NotesSearch {
                scope,
                query,
                request_id,
            } => format!(
                "kind: notes.search\nscope: {}\nrequest_id: {request_id}\nquery: {query}",
                scope.arg()
            ),
            Effect::TerminalClear { session_id } => {
                format!("kind: terminal.clear\nsession_id: {session_id}")
            }
            Effect::TerminalRestart { session_id, cwd } => format!(
                "kind: terminal.restart\nsession_id: {session_id}\ncwd: {}",
                cwd.as_deref().unwrap_or("~")
            ),
            Effect::TerminalClose { session_id } => {
                format!("kind: terminal.close\nsession_id: {session_id}")
            }
            Effect::AccountStartGoogleOAuth {
                account_id,
                client_id,
                client_secret,
                enable_mail,
                enable_calendar,
            } => {
                let mut out = format!(
                    "kind: accounts.google_oauth\nmail_enabled: {enable_mail}\ncalendar_enabled: {enable_calendar}"
                );
                if let Some(aid) = account_id {
                    out.push_str(&format!("\naccount_id: {aid}"));
                }
                if let Some(cid) = client_id {
                    out.push_str(&format!("\nclient_id: {cid}"));
                }
                if client_secret.is_some() {
                    out.push_str("\nclient_secret: [redacted]");
                }
                out
            }
            Effect::AccountSetServices {
                account_id,
                mail_enabled,
                calendar_enabled,
            } => format!(
                "kind: accounts.set_services\naccount_id: {account_id}\nmail_enabled: {mail_enabled}\ncalendar_enabled: {calendar_enabled}"
            ),
            Effect::AccountDisconnect {
                account_id,
                force_discard_pending,
            } => format!(
                "kind: accounts.disconnect\naccount_id: {account_id}\nforce_discard_pending: {force_discard_pending}"
            ),
            Effect::CalendarSync { account_id } => {
                format!("kind: calendar.sync\naccount_id: {account_id:?}")
            }
            Effect::CalendarEnsureRange {
                start_date,
                end_date,
            } => format!(
                "kind: calendar.ensure_range\nstart_date: {start_date}\nend_date: {end_date}"
            ),
            Effect::CalendarSetSourceVisible { source_id, visible } => format!(
                "kind: calendar.source.visible\nsource_id: {source_id}\nvisible: {visible}"
            ),
            Effect::CalendarSaveDraft { draft } => format!(
                "kind: calendar.draft.save\ndraft_id: {}\nrevision: {}\ntitle: {}\nstart: {}\nend: {}\nzone: {}",
                draft.id,
                draft.revision,
                draft.form.title,
                draft.form.start,
                draft.form.end,
                draft.form.zone
            ),
            Effect::CalendarConvertDraftZone {
                draft_id,
                expected_revision,
                from_zone,
                to_zone,
                start_local,
                end_local,
            } => format!(
                "kind: calendar.draft.convert_zone\ndraft_id: {draft_id}\nexpected_revision: {expected_revision}\nfrom_zone: {from_zone}\nto_zone: {to_zone}\nstart_local: {start_local}\nend_local: {end_local}"
            ),
            Effect::CalendarDiscardDraft { draft_id } => {
                format!("kind: calendar.draft.discard\ndraft_id: {draft_id}")
            }
            Effect::CalendarCommitDraft { draft_id, revision } => format!(
                "kind: calendar.draft.commit\ndraft_id: {draft_id}\nrevision: {revision}"
            ),
            Effect::CalendarQuickReschedule {
                event_id,
                new_start,
                new_end,
                zone,
                scope,
                notify,
                ..
            } => format!(
                "kind: calendar.event.reschedule\nevent_id: {event_id}\nstart: {new_start}\nend: {new_end}\nzone: {zone}\nscope: {}\nnotify: {notify}",
                scope.as_str()
            ),
            Effect::CalendarDeleteEvent {
                event_id,
                scope,
                notify,
                ..
            } => format!(
                "kind: calendar.event.delete\nevent_id: {event_id}\nscope: {}\nnotify: {notify}",
                scope.as_str()
            ),
            Effect::CalendarRespond { event_id, response } => format!(
                "kind: calendar.event.rsvp\nevent_id: {event_id}\nresponse: {}",
                response.as_str()
            ),
            Effect::CalendarRetryOp { op_id } => {
                format!("kind: calendar.op.retry\nop_id: {op_id}")
            }
            Effect::CalendarDismissDraftError { draft_id } => {
                format!("kind: calendar.draft.dismiss_error\ndraft_id: {draft_id}")
            }
            Effect::CalendarCheckAvailability {
                request_id,
                draft_id,
                account_id,
                date,
                duration_mins,
                zone,
                guests,
                ..
            } => format!(
                "kind: calendar.availability\nrequest_id: {request_id}\ndraft_id: {draft_id}\naccount_id: {account_id}\ndate: {date}\nduration_mins: {duration_mins}\nzone: {zone}\nguests: {}",
                guests.join(", ")
            ),
            Effect::RssQueryArticles {
                filter,
                persist_filter,
            } => format!("kind: rss.query\nfilter: {filter}\npersist: {persist_filter}"),
            Effect::RssLoadArticle { article_id } => {
                format!("kind: rss.article.load\narticle_id: {article_id}")
            }
            Effect::RssMarkSeen { article_ids, seen } => format!(
                "kind: rss.seen\nseen: {seen}\narticles:\n- {}",
                article_ids.join("\n- ")
            ),
            Effect::RssSubscribe { raw_url, .. } => format!("kind: rss.subscribe\nurl: {raw_url}"),
            Effect::RssSetFeedsSubscribed {
                feed_ids,
                subscribed,
            } => format!(
                "kind: rss.feeds.subscribed\nsubscribed: {subscribed}\nfeeds:\n- {}",
                feed_ids.join("\n- ")
            ),
            Effect::RssImportOpml { input, .. } => {
                format!("kind: rss.import_opml\nbytes: {}", input.len())
            }
            Effect::RssRefresh { feed_ids } => match feed_ids {
                Some(ids) => format!("kind: rss.refresh\nfeeds:\n- {}", ids.join("\n- ")),
                None => "kind: rss.refresh\nall: true".into(),
            },
            Effect::FilesListDir { panel_id, request_id, dir } => {
                format!("kind: files.list_dir\npanel_id: {panel_id}\nrequest_id: {request_id}\ndir: {dir}")
            }
            Effect::FilesLoadCard { panel_id, request_id, path, .. } => {
                format!("kind: files.load_card\npanel_id: {panel_id}\nrequest_id: {request_id}\npath: {path}")
            }
            Effect::FilesResolveGoTo { panel_id, request_id, input } => {
                format!("kind: files.resolve_goto\npanel_id: {panel_id}\nrequest_id: {request_id}\ninput: {input}")
            }
            Effect::FilesClosePdfDoc { doc_id } => {
                format!("kind: files.pdf.close\ndoc_id: {doc_id}")
            }
            Effect::FilesCompletePath { panel_id, request_id, input } => {
                format!("kind: files.complete_path\npanel_id: {panel_id}\nrequest_id: {request_id}\ninput: {input}")
            }
            Effect::FilesRunOp { origin_panel_id, origin_path, op } => {
                format!("kind: files.run_op\npanel_id: {origin_panel_id}\norigin_path: {origin_path}\nop: {op:?}")
            }
            Effect::FilesCancelRun { run_id } => format!("kind: files.cancel_run\nrun_id: {run_id}"),
            Effect::FilesUndo { origin_panel_id } => {
                format!("kind: files.undo\npanel_id: {origin_panel_id}")
            }
            Effect::FilesRedo { origin_panel_id } => {
                format!("kind: files.redo\npanel_id: {origin_panel_id}")
            }
            Effect::FilesOpenOs { path, is_attachment } => {
                format!("kind: files.open\npath: {path}\nis_attachment: {is_attachment}")
            }
            Effect::FilesWatchDirs { dirs } => {
                format!("kind: files.watch\ndirs:\n- {}", dirs.join("\n- "))
            }
            Effect::FilesRequestStoragePermission => "kind: files.permission".into(),
            Effect::FilesMediaControl { panel_id, media_id, local_path, playing, seek_ms, release } => {
                format!("kind: files.media\npanel_id: {panel_id}\nmedia_id: {media_id}\npath: {local_path}\nplaying: {playing}\nseek_ms: {seek_ms:?}\nrelease: {release}")
            }
            Effect::FilesPdfCopyText { panel_id, doc_id, start_page, start_glyph, end_page, end_glyph } => {
                format!("kind: files.pdf.copy\npanel_id: {panel_id}\ndoc_id: {doc_id}\nstart: {start_page}:{start_glyph}\nend: {end_page}:{end_glyph}")
            }
            Effect::FilesAttachPathsToDraft { panel_id, draft_id, paths } => {
                format!("kind: files.attach_to_draft\npanel_id: {panel_id}\ndraft_id: {draft_id}\npaths:\n- {}", paths.join("\n- "))
            }
        }
    }
}

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EffectStatus {
    Applied,
    Failed(String),
}

impl EffectStatus {
    pub fn is_failed(&self) -> bool {
        matches!(self, EffectStatus::Failed(_))
    }

    pub fn badge_label(&self) -> &'static str {
        match self {
            EffectStatus::Applied => "ok",
            EffectStatus::Failed(_) => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EffectRecord {
    pub id: u64,
    pub kind: String,
    pub category: String,
    pub summary: String,
    pub subtitle: String,
    pub status: EffectStatus,
    pub effect: Effect,
}

/// Maximum structured effect records retained in memory for the Effects system panel.
const MAX_EFFECT_RECORDS: usize = 256;

#[derive(Clone, Debug, Default)]
pub struct EffectLog {
    pending: Vec<Effect>,
    pending_ids: Vec<u64>,
    records: Vec<EffectRecord>,
    next_id: u64,
}

impl EffectLog {
    pub fn push(&mut self, effect: Effect) -> u64 {
        self.push_with_status(effect, EffectStatus::Applied)
    }

    /// Enqueues a high-frequency read-only effect (e.g., SQL Explorer page/row hydration) for the
    /// host shell without appending to the bounded 256-entry user-facing Effects Log.
    pub fn push_ephemeral(&mut self, effect: Effect) {
        self.pending.push(effect);
        self.pending_ids.push(0);
    }

    pub fn push_with_status(&mut self, effect: Effect, status: EffectStatus) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let record = EffectRecord {
            id,
            kind: effect.kind_code().into(),
            category: effect.category().into(),
            summary: effect.summary(),
            subtitle: effect.subtitle(),
            status: status.clone(),
            effect: effect.clone(),
        };
        self.records.push(record);
        if self.records.len() > MAX_EFFECT_RECORDS {
            let overflow = self.records.len() - MAX_EFFECT_RECORDS;
            self.records.drain(0..overflow);
        }
        if !status.is_failed() {
            self.pending.push(effect);
            self.pending_ids.push(id);
        }
        id
    }

    /// Records an already-executed audit entry in `system.effects` without queuing it for host drain.
    pub fn record_audit(&mut self, effect: Effect, status: EffectStatus) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let record = EffectRecord {
            id,
            kind: effect.kind_code().into(),
            category: effect.category().into(),
            summary: effect.summary(),
            subtitle: effect.subtitle(),
            status,
            effect,
        };
        self.records.push(record);
        if self.records.len() > MAX_EFFECT_RECORDS {
            let overflow = self.records.len() - MAX_EFFECT_RECORDS;
            self.records.drain(0..overflow);
        }
        id
    }

    pub fn mark_failed(&mut self, id: u64, reason: impl Into<String>) -> bool {
        let Some(rec) = self.records.iter_mut().find(|r| r.id == id) else {
            return false;
        };
        rec.status = EffectStatus::Failed(reason.into());
        true
    }

    pub fn mark_applied(&mut self, id: u64) -> bool {
        let Some(rec) = self.records.iter_mut().find(|r| r.id == id) else {
            return false;
        };
        rec.status = EffectStatus::Applied;
        true
    }

    pub fn retry(&mut self, id: u64) -> Option<Effect> {
        let rec = self.records.iter_mut().find(|r| r.id == id)?;
        rec.status = EffectStatus::Applied;
        let eff = rec.effect.clone();
        self.pending.push(eff.clone());
        self.pending_ids.push(id);
        Some(eff)
    }

    pub fn retry_all_failed(&mut self) -> usize {
        let mut count = 0;
        for rec in &mut self.records {
            if rec.status.is_failed() {
                rec.status = EffectStatus::Applied;
                self.pending.push(rec.effect.clone());
                self.pending_ids.push(rec.id);
                count += 1;
            }
        }
        count
    }

    /// Inspects pending effects without draining them (use with `clear_pending` after
    /// serialization/delivery succeeds so failed FFI/JSON encoding never drops effects).
    pub fn peek_pending(&self) -> &[Effect] {
        &self.pending
    }

    /// Clears the pending effect queue after the host has safely accepted it.
    pub fn clear_pending(&mut self) {
        self.pending.clear();
        self.pending_ids.clear();
    }

    /// Drains newly emitted effects for the host shell (macOS/Android/test runner) to execute.
    pub fn drain_pending(&mut self) -> Vec<Effect> {
        self.pending_ids.clear();
        std::mem::take(&mut self.pending)
    }

    /// Drains newly emitted effects paired with their `EffectRecord` IDs so async runtimes
    /// can report completion or failure back to the exact `system.effects` entry.
    pub fn drain_pending_with_ids(&mut self) -> Vec<(u64, Effect)> {
        let ids = std::mem::take(&mut self.pending_ids);
        let effs = std::mem::take(&mut self.pending);
        ids.into_iter().zip(effs).collect()
    }

    /// Drains only pending effects matching `pred`, preserving exact `EffectRecord` IDs and FIFO
    /// order for all non-matching effects remaining in the queue.
    pub fn drain_matching_with_ids(
        &mut self,
        mut pred: impl FnMut(&Effect) -> bool,
    ) -> Vec<(u64, Effect)> {
        let ids = std::mem::take(&mut self.pending_ids);
        let effs = std::mem::take(&mut self.pending);
        let mut matched = Vec::new();
        for (id, eff) in ids.into_iter().zip(effs) {
            if pred(&eff) {
                matched.push((id, eff));
            } else {
                self.pending_ids.push(id);
                self.pending.push(eff);
            }
        }
        matched
    }

    /// Bounded history of raw effects emitted during this session (for assertions & inspection).
    pub fn recorded(&self) -> Vec<Effect> {
        self.records.iter().map(|r| r.effect.clone()).collect()
    }

    /// Structured history of all effects for the dedicated Effects system panel.
    pub fn records(&self) -> &[EffectRecord] {
        &self.records
    }

    pub fn record_by_id(&self, id: u64) -> Option<&EffectRecord> {
        self.records.iter().find(|r| r.id == id)
    }

    pub fn failed_count(&self) -> usize {
        self.records.iter().filter(|r| r.status.is_failed()).count()
    }
}

/// Deterministic clock abstraction so animations, timestamps, and headless scripts
/// never depend on wall-clock flakiness.
pub trait Clock {
    fn now_ms(&self) -> u64;
}

#[derive(Clone, Debug, Default)]
pub struct FakeClock {
    now_ms: u64,
}

impl FakeClock {
    pub fn new(start_ms: u64) -> Self {
        Self { now_ms: start_ms }
    }

    pub fn advance_ms(&mut self, delta: u64) {
        self.now_ms = self.now_ms.saturating_add(delta);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_effects_skip_pending_and_retry_enqueues_once() {
        let mut log = EffectLog::default();
        let failed_id = log.push_with_status(
            Effect::SyncWorkspace {
                service: "sync".into(),
                detail: "offline".into(),
            },
            EffectStatus::Failed("timeout".into()),
        );
        assert!(log.peek_pending().is_empty());
        assert_eq!(log.failed_count(), 1);

        assert!(log.retry(failed_id).is_some());
        assert_eq!(log.failed_count(), 0);
        assert_eq!(log.peek_pending().len(), 1);
        log.clear_pending();
        assert!(log.drain_pending().is_empty());

        assert!(log.mark_failed(failed_id, "re-failed"));
        assert_eq!(log.failed_count(), 1);
        assert_eq!(log.retry_all_failed(), 1);
        assert_eq!(log.failed_count(), 0);
    }

    #[test]
    fn effect_log_caps_retained_records() {
        let mut log = EffectLog::default();
        for i in 0..(MAX_EFFECT_RECORDS + 32) {
            log.push(Effect::CopyToClipboard {
                label: format!("clip-{i}"),
                text: "payload".into(),
            });
        }
        assert_eq!(log.records().len(), MAX_EFFECT_RECORDS);
        assert_eq!(log.records().first().unwrap().id, 33);
    }
}
