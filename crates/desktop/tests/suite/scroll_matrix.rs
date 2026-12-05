use std::collections::HashSet;

use gpui::{
    Entity, Keystroke, Modifiers, ScrollDelta, ScrollWheelEvent, TestAppContext, TouchPhase,
    VisualTestContext, point, px, size,
};
use superapp_core::apps::{AgentSessionData, SqlTableData};
use superapp_core::history::NavEventKind;
use superapp_core::mail_model::{DraftLifecycle, MailSyncPhase, QuotedRichContent};
use superapp_core::{
    Effect, FeedEntry, HierarchyId, LocusId, MailAccount, MailDraftRecord, MailFolder,
    MailHydration, MailMessageRecord, MailProviderKind, MailThreadRecord, OverlayMode,
    PanelId, PanelKey, PanelState, ShellState,
};
use superapp_desktop::{DesktopTestProbe, MailRuntimeMode, ShellDeps, SuperappShell};

/// Compile-time exhaustive classifier over every `OverlayMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayScrollClass {
    None,
    ScrollableSheet,
    ScrollableList,
}

fn classify_overlay(mode: OverlayMode) -> OverlayScrollClass {
    match mode {
        OverlayMode::None => OverlayScrollClass::None,
        OverlayMode::Help | OverlayMode::ContextInspector => OverlayScrollClass::ScrollableSheet,
        OverlayMode::Launcher | OverlayMode::History => OverlayScrollClass::ScrollableList,
    }
}

/// Compile-time exhaustive classifier over every `PanelState` variant.
/// Returns `(scroll_class, variant_slot)` so adding ANY new `PanelState` variant causes a
/// compile error here AND automatically requires extending `PANEL_STATE_VARIANT_SLOTS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelScrollClass {
    ListView,
    ScrollableDocument,
    TerminalSurface,
    SpatialGrid,
}

const PANEL_STATE_VARIANT_SLOTS: [usize; 36] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 33, 34, 35,
];

fn classify_panel_state(state: &PanelState) -> (PanelScrollClass, usize) {
    match state {
        PanelState::MailInbox { .. } => (PanelScrollClass::ListView, 0),
        PanelState::MailAccounts { .. } => (PanelScrollClass::ListView, 1),
        PanelState::SqlTables { .. } => (PanelScrollClass::ListView, 2),
        PanelState::SqlQueryView { .. } => (PanelScrollClass::ListView, 3),
        PanelState::AgentSessions { .. } => (PanelScrollClass::ListView, 4),
        PanelState::EffectsLog { .. } => (PanelScrollClass::ListView, 5),
        PanelState::NavHistoryLog { .. } => (PanelScrollClass::ListView, 6),
        PanelState::MailThread { .. } => (PanelScrollClass::ScrollableDocument, 7),
        PanelState::MailDraft { .. } => (PanelScrollClass::ScrollableDocument, 8),
        PanelState::MailAccountSetup { .. } => (PanelScrollClass::ScrollableDocument, 9),
        PanelState::SqlRowInspector { .. } => (PanelScrollClass::ScrollableDocument, 10),
        PanelState::AgentConversation { .. } => (PanelScrollClass::ScrollableDocument, 11),
        PanelState::EffectDetail { .. } => (PanelScrollClass::ScrollableDocument, 12),
        PanelState::AgentSettings { .. } => (PanelScrollClass::ScrollableDocument, 13),
        PanelState::CustomPanelList { .. } => (PanelScrollClass::ListView, 14),
        PanelState::CustomPanelDetail { .. } => (PanelScrollClass::ScrollableDocument, 15),
        PanelState::CustomPanel { .. } => (PanelScrollClass::ScrollableDocument, 16),
        PanelState::SystemSync { .. } => (PanelScrollClass::ScrollableDocument, 17),
        PanelState::NotesList { .. } => (PanelScrollClass::ListView, 18),
        PanelState::NotesEditor { .. } => (PanelScrollClass::ScrollableDocument, 19),
        PanelState::Terminal { .. } => (PanelScrollClass::TerminalSurface, 20),
        PanelState::AccountDetail { .. } => (PanelScrollClass::ScrollableDocument, 21),
        PanelState::CalendarGrid { .. } => (PanelScrollClass::SpatialGrid, 22),
        PanelState::CalendarAgenda { .. } => (PanelScrollClass::ListView, 23),
        PanelState::CalendarMonth { .. } => (PanelScrollClass::SpatialGrid, 24),
        PanelState::CalendarEvent { .. } => (PanelScrollClass::ScrollableDocument, 25),
        PanelState::CalendarDraft { .. } => (PanelScrollClass::ScrollableDocument, 26),
        PanelState::CalendarAvailability { .. } => (PanelScrollClass::ScrollableDocument, 27),
        PanelState::CalendarSources { .. } => (PanelScrollClass::ListView, 28),
        PanelState::RssArticles { .. } => (PanelScrollClass::ListView, 29),
        PanelState::RssFeeds { .. } => (PanelScrollClass::ListView, 30),
        PanelState::RssArticle { .. } => (PanelScrollClass::ScrollableDocument, 31),
        PanelState::RssAddFeed { .. } => (PanelScrollClass::ScrollableDocument, 32),
        PanelState::RssImport { .. } => (PanelScrollClass::ScrollableDocument, 33),
        PanelState::FilesDir { .. } => (PanelScrollClass::ListView, 34),
        PanelState::FilesCard { .. } => (PanelScrollClass::ScrollableDocument, 35),
    }
}

fn long_text(prefix: &str, lines: usize) -> String {
    (0..lines)
        .map(|i| {
            format!(
                "{prefix} line {i:02} — overflow fixture paragraph ensuring real vertical scroll range inside native GPUI."
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Builds a rich overflowing `ShellState` where EVERY ONE of the 7 `ListView` kinds and ALL 7
/// `ScrollableDocument` kinds has substantial overflowing content (`max_offset > 50px`).
fn build_overflowing_workspace_state(inbox_count: usize) -> ShellState {
    let mut state = ShellState::demo();
    let mut hydration = MailHydration::default();

    // 40 mail accounts for `mail.accounts`
    for i in 0..40 {
        hydration.accounts.push(MailAccount {
            id: format!("fm:acc{i:02}@example.com"),
            provider: MailProviderKind::Fastmail,
            email: format!("acc{i:02}@example.com"),
            display_name: format!("Account {i:02}"),
            last_synced_label: "Just now".into(),
            syncing: false,
            last_error: None,
            aliases: vec![],
            sync_phase: MailSyncPhase::Idle,
            synced_messages: 100,
            synced_threads: 50,
            remote_total: Some(100),
            backfill_done: true,
            pending_ops: 0,
            google_sub: String::new(),
            granted_scopes: String::new(),
            mail_enabled: true,
            calendar_enabled: false,
            calendar_last_error: None,
        });
    }

    // `inbox_count` threads for `mail.inbox` + long body for `mail.thread`
    for i in 0..inbox_count {
        hydration.threads.push(MailThreadRecord {
            id: format!("fm:test:t:{i:04}"),
            account_id: "fm:acc00@example.com".into(),
            account_label: "Account 00".into(),
            remote_thread_id: format!("rt-{i:04}"),
            folder: MailFolder::Inbox,
            subject: format!(
                "{}Thread #{i:04}: Engineering Scroll Matrix",
                if i < 2 { "NEEDLE " } else { "" }
            ),
            snippet: format!("Snippet text for row {i:04}"),
            from_name: format!("Sender {i}"),
            from_email: format!("sender{i}@example.com"),
            last_message_at: 1_730_000_000_000 - (i as i64) * 60_000,
            time_label: "10:00".into(),
            unread: i % 3 == 0,
            starred: i < 2,
            has_attachments: false,
            has_draft: false,
            message_count: 1,
            messages_loaded: true,
            messages: vec![MailMessageRecord {
                id: format!("fm:test:m:{i:04}"),
                thread_id: format!("fm:test:t:{i:04}"),
                account_id: "fm:acc00@example.com".into(),
                remote_message_id: format!("rm-{i:04}"),
                rfc_message_id: None,
                in_reply_to: None,
                references: None,
                from_name: format!("Sender {i}"),
                from_email: format!("sender{i}@example.com"),
                reply_to: None,
                to: vec!["me@example.com".into()],
                cc: vec![],
                date_ms: 1_730_000_000_000 - (i as i64) * 60_000,
                date_label: "10:00".into(),
                unread: i % 3 == 0,
                starred: i < 2,
                is_draft: false,
                body_plain: long_text(&format!("Mail thread #{i:04}"), 80),
                has_html: false,
                reader_doc: None,
                original_doc: None,
                attachments: vec![],
                inline_parts: vec![],
                list_unsubscribe: None,
                list_unsubscribe_post: None,
            }],
        });
    }
    hydration.drafts.push(MailDraftRecord {
        id: "draft-scroll-00".into(),
        account_id: "fm:acc00@example.com".into(),
        alias_id: "alias-0".into(),
        from_address: "acc00@example.com".into(),
        from_name: "Account 00".into(),
        remote_draft_id: None,
        remote_thread_id: None,
        thread_id: None,
        in_reply_to: None,
        references: None,
        to: "recipient@example.com".into(),
        cc: "team@example.com".into(),
        subject: "Overflowing Draft Subject".into(),
        body_plain: long_text("Draft body paragraph", 60),
        include_quoted: false,
        quoted: QuotedRichContent::default(),
        attachments: vec![],
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    });
    state.apply_mail_hydration(hydration);

    // 40 SQL tables + 40 rows + 35 columns on `tbl_00` (so `sql.row` overflows cleanly!)
    state.store.sql_tables.clear();
    let cols: Vec<String> = (0..35).map(|c| format!("col_{c:02}")).collect();
    let rows: Vec<Vec<String>> = (0..40)
        .map(|r| {
            (0..35)
                .map(|c| format!("row_{r:02}_val_{c:02}_payload_text"))
                .collect()
        })
        .collect();
    for i in 0..40 {
        state.store.sql_tables.push(SqlTableData {
            name: format!("tbl_{i:02}"),
            row_count: 40,
            size_label: "128 KB".into(),
            description: format!("SQL table {i:02}"),
            schema_sql: format!("CREATE TABLE tbl_{i:02} (id INTEGER PRIMARY KEY);"),
            columns: cols.clone(),
            rows: rows.clone(),
            ..Default::default()
        });
    }

    // 40 agent sessions + 40 long turns on `ag-00`
    state.store.agent_sessions.clear();
    let turns: Vec<FeedEntry> = (0..30)
        .map(|i| FeedEntry {
            id: format!("turn-{i:02}"),
            author: if i % 2 == 0 { "User" } else { "Agent" }.into(),
            role: Some("session".into()),
            timestamp: "10:00".into(),
            body: long_text(&format!("Turn #{i:02}"), 4),
            emphasized: i % 2 == 1,
            rich_body: None,
            collapsed: false,
            preview_snippet: String::new(),
            recipients_summary: None,
            attachments: vec![],
            is_draft: false,
            draft_status: None,
            draft_target: None,
        })
        .collect();
    for i in 0..40 {
        state.store.agent_sessions.push(AgentSessionData {
            id: format!("ag-{i:02}"),
            title: format!("Agent Session #{i:02}"),
            model: "superapp-pro".into(),
            status: "ready".into(),
            summary: format!("Session summary {i:02}"),
            attached_context: "mail.inbox".into(),
            turns: if i == 0 { turns.clone() } else { Vec::new() },
        });
    }

    // 40 effects in `effects` (with huge text payload on effect #1 for `system.effect` detail!)
    state.effects.push(Effect::CopyToClipboard {
        label: "Long Effect Payload".into(),
        text: long_text("Effect payload detail", 80),
    });
    for i in 1..40 {
        state.effects.push(Effect::CopyToClipboard {
            label: format!("Effect #{i:02}"),
            text: format!("payload-{i:02}"),
        });
    }

    // Seed 35 distinct nav history entries so BOTH `system.history` AND `OverlayMode::History` overflow!
    for i in 0..35 {
        state.history.record(
            NavEventKind::OpenedPanel,
            LocusId(1),
            0,
            HierarchyId(1),
            PanelId(100 + i as u64),
            PanelKey::new("sql.query", format!("tbl_{i:02}")),
            format!("History Entry #{i:02}"),
        );
    }

    // Seed 35 custom panels + detailed source for `custom.panels`, `custom.panel_detail`, and `custom.<slug>`
    let mut cp_panels = Vec::new();
    for i in 0..35 {
        cp_panels.push(superapp_core::CustomPanelSummary {
            slug: format!("scroll-panel-{i:02}"),
            title: format!("Custom Scroll Panel #{i:02}"),
            subtitle: format!("Scroll test panel #{i:02}"),
            description: "Overflowing custom panel summary".into(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: superapp_core::CustomPanelCapability::DEFAULT_SET.to_vec(),
            version: 1,
            enabled: true,
            last_error: None,
            created_ms: 1_730_000_000_000 - (i as i64) * 1000,
            updated_ms: 1_730_000_000_000 - (i as i64) * 1000,
        });
    }
    let detail_00 = superapp_core::CustomPanelDetail {
        summary: cp_panels[0].clone(),
        code_js: long_text("// custom panel source", 40),
        revisions: vec![superapp_core::CustomPanelRevision {
            id: 1,
            slug: cp_panels[0].slug.clone(),
            version: 1,
            title: cp_panels[0].title.clone(),
            code_js: long_text("// custom panel source", 40),
            note: "Initial scroll fixture".into(),
            capabilities: superapp_core::CustomPanelCapability::DEFAULT_SET.to_vec(),
            created_ms: 1_730_000_000_000,
        }],
    };
    state.apply_custom_panels_hydration(superapp_core::CustomPanelsHydration {
        panels: cp_panels,
        details: vec![detail_00],
    });

    // Seed 40 active notes + overflowing Markdown body on `note-scroll-00` for `notes.list` & `notes.editor`
    let mut active_notes = Vec::new();
    let mut loaded_notes = std::collections::HashMap::new();
    let long_note_body = format!(
        "# Note Scroll #00\n\n{}",
        long_text("Markdown **bold** *italic* `code` paragraph", 55)
    );
    for i in 0..40 {
        let id = format!("note-scroll-{i:02}");
        let body = if i == 0 {
            long_note_body.clone()
        } else {
            format!("# Scroll Note #{i:02}\n\nSummary body {i:02}")
        };
        let rev = superapp_core::compute_note_revision(&id, &body);
        let ts = 1_730_000_000_000 - (i as i64) * 60_000;
        active_notes.push(superapp_core::NoteSummary {
            id: id.clone(),
            title: superapp_core::derive_note_title(&body),
            excerpt: superapp_core::derive_note_excerpt(&body),
            revision: rev.clone(),
            body_bytes: body.len(),
            created_ms: ts,
            updated_ms: ts,
            trashed_ms: None,
            time_label: "10:00".into(),
        });
        if i == 0 {
            loaded_notes.insert(
                id.clone(),
                superapp_core::NoteRecord {
                    id,
                    title: superapp_core::derive_note_title(&body),
                    excerpt: superapp_core::derive_note_excerpt(&body),
                    body,
                    revision: rev,
                    created_ms: ts,
                    updated_ms: ts,
                    trashed_ms: None,
                    deleted_ms: None,
                    time_label: "10:00".into(),
                },
            );
        }
    }
    state.store.notes = superapp_core::NotesHydration {
        active_notes,
        trashed_notes: Vec::new(),
        loaded_notes,
    };

    // Seed overflowing Calendar fixtures (40 sources, 45 events, rich description & availability tracks)
    let mut cal = state.store.calendar.clone();
    cal.sources.clear();
    cal.events.clear();
    for i in 0..40 {
        cal.sources.push(superapp_core::CalendarSourceRecord {
            id: format!("src-scroll-{i:02}"),
            account_id: "fm:acc00@example.com".into(),
            account_email: "acc00@example.com".into(),
            remote_id: format!("cal-{i:02}"),
            title: format!("Calendar Source #{i:02}"),
            time_zone: "UTC".into(),
            access_role: superapp_core::CalendarAccessRole::Owner,
            is_primary: i == 0,
            supports_meet: true,
            visible: true,
            last_synced_label: "Just now".into(),
            last_error: None,
        });
    }
    for i in 0..45 {
        let day = superapp_core::CivilDate::parse(&cal.today_date)
            .unwrap()
            .add_days((i / 3) as i64)
            .format();
        let start_min = (9 * 60 + (i % 3) * 90) as u16;
        let end_min = start_min + 60;
        let notes = if i == 0 {
            long_text("Calendar event notes", 40)
        } else {
            format!("Calendar scroll item {i:02}")
        };
        cal.events.push(superapp_core::CalendarEventRecord {
            id: format!("ev-scroll-{i:02}"),
            source_id: "src-scroll-00".into(),
            account_id: "fm:acc00@example.com".into(),
            account_email: "acc00@example.com".into(),
            calendar_title: "Calendar Source #00".into(),
            remote_id: format!("rev-{i:02}"),
            ical_uid: format!("uid-{i:02}"),
            recurring_event_id: None,
            title: format!("Calendar Event #{i:02}"),
            start_ms: cal.now_ms + (i as i64) * 3_600_000,
            end_ms: cal.now_ms + (i as i64) * 3_600_000 + 3_600_000,
            start_date: day.clone(),
            end_date: day,
            start_min,
            end_min,
            all_day: false,
            event_tz: "UTC".into(),
            event_start_iso: String::new(),
            event_end_iso: String::new(),
            time_label: format!(
                "{} – {}",
                superapp_core::format_hm(start_min),
                superapp_core::format_hm(end_min)
            ),
            when_label: "Mon 15 Jun · 09:00 – 10:00 (UTC)".into(),
            location: "Room 4B".into(),
            description_plain: notes.clone(),
            description_doc: Some(superapp_core::RichDoc::plain_text(&notes)),
            organizer_email: "acc00@example.com".into(),
            organizer_name: "Account 00".into(),
            attendees: Vec::new(),
            self_response: superapp_core::RsvpStatus::Accepted,
            status: "confirmed".into(),
            event_type: "default".into(),
            visibility: "default".into(),
            transparent: false,
            recurrence_summary: String::new(),
            recurrence_rules: Vec::new(),
            reminders_summary: "default".into(),
            video_url: None,
            video_provider: None,
            html_link: None,
            etag: "\"e1\"".into(),
            is_primary_calendar: true,
            can_edit: true,
            can_rsvp: false,
            can_delete: true,
            is_organizer: true,
            guests_can_modify: false,
            guests_can_invite: true,
            guests_can_see_other_guests: true,
            has_pending_op: false,
            pending_op_error: None,
        });
    }
    let avail_tracks: Vec<superapp_core::AvailabilityTrack> = (0..12)
        .map(|i| superapp_core::AvailabilityTrack {
            id: format!("guest-{i:02}@example.com"),
            label: format!("Guest #{i:02}"),
            detail: "Checked".into(),
            coverage: superapp_core::TrackCoverage::Checked,
            optional: false,
            busy: vec![],
        })
        .collect();
    cal.availabilities.push(superapp_core::CalendarAvailabilityRecord {
        id: "avail-scroll-00".into(),
        draft_id: "draft-scroll-cal".into(),
        account_id: "fm:acc00@example.com".into(),
        date: cal.today_date.clone(),
        window_start_min: 8 * 60,
        window_end_min: 19 * 60,
        duration_mins: 30,
        zone: "UTC".into(),
        guests_fingerprint: String::new(),
        state: "ready".into(),
        checked_at_ms: cal.now_ms,
        last_error: None,
        tracks: avail_tracks,
    });
    state.apply_calendar_hydration(cal);

    // Seed 35 RSS feeds + 40 unread articles + long article body for all 5 RSS panels.
    let mut rss_feeds = Vec::new();
    for i in 0..35 {
        rss_feeds.push(superapp_core::rss_model::RssFeedSummary {
            id: format!("rss-feed-{i:02}"),
            url: format!("https://feed{i:02}.example.com/rss.xml"),
            title: format!("Engineering Feed #{i:02}"),
            unseen_count: if i == 0 { 40 } else { 1 },
            checked_ms: Some(1_788_256_800_000),
            error: String::new(),
            refreshing: false,
        });
    }
    let mut rss_articles = Vec::new();
    for i in 0..40 {
        rss_articles.push(superapp_core::rss_model::RssArticleSummary {
            id: format!("rss-art-{i:02}"),
            feed_id: "rss-feed-00".into(),
            feed_title: "Engineering Feed #00".into(),
            title: format!("RSS Scroll Article #{i:02}"),
            url: format!("https://feed00.example.com/posts/{i:02}"),
            author: "Ada Lovelace".into(),
            published_ms: 1_787_904_000_000 + (i as i64) * 3_600_000,
            local_date: String::new(),
            snippet: format!("Snippet for RSS scroll article #{i:02}."),
            seen: false,
        });
    }
    state.store.rss = superapp_core::rss_model::RssHydration {
        feeds: rss_feeds,
        articles: rss_articles,
        articles_by_filter: std::collections::BTreeMap::new(),
        total_unseen: 40,
        active_filter: "@unseen".into(),
        persisted_filter: "@unseen".into(),
        refreshing: false,
        authors: vec!["Ada Lovelace".into()],
        db_rev: 1,
    };
    state.store.rss_article_cache.insert(
        "rss-art-00".into(),
        superapp_core::rss_model::RssArticleDetail {
            id: "rss-art-00".into(),
            feed_id: "rss-feed-00".into(),
            feed_title: "Engineering Feed #00".into(),
            title: "RSS Scroll Article #00".into(),
            url: "https://feed00.example.com/posts/00".into(),
            author: "Ada Lovelace".into(),
            published_ms: 1_787_904_000_000,
            seen: false,
            has_body: true,
            reader_doc: superapp_core::RichDoc::plain_text(&long_text("RSS Article paragraph", 50)),
            original_doc: None,
        },
    );

    // Seed 35 directory entries + a long text file card so `files.dir` & `files.card` overflow!
    let mut file_entries = Vec::new();
    for i in 0..35 {
        file_entries.push(superapp_core::FileEntry {
            path: format!("~/scroll_dir/file_{i:02}.txt"),
            name: format!("file_{i:02}.txt"),
            kind: superapp_core::FileKind::Text,
            is_dir: false,
            is_symlink: false,
            symlink_target: None,
            broken_symlink: false,
            hidden: false,
            size_bytes: 1024 + (i as u64) * 128,
            modified_secs: 1_730_000_000 - (i as i64) * 60,
            modified_label: "Nov 14".into(),
            modified_ymd: 2024_1114,
            read_only: false,
        });
    }
    state.store.files.dirs.insert(
        "~/scroll_dir".into(),
        superapp_core::FilesDirListing {
            dir_path: "~/scroll_dir".into(),
            real_path: "/home/demo/scroll_dir".into(),
            entries: file_entries.clone(),
            loading: false,
            error: None,
            storage_permission_required: false,
            revision: 1,
        },
    );
    state.store.files.cards.insert(
        "~/scroll_dir/file_00.txt".into(),
        superapp_core::FileCardData {
            display_path: "~/scroll_dir/file_00.txt".into(),
            real_path: "/home/demo/scroll_dir/file_00.txt".into(),
            entry: Some(file_entries[0].clone()),
            mime_type: "text/plain".into(),
            is_markdown: false,
            markdown_rich: None,
            viewer: superapp_core::FileViewerContent::Text {
                content: long_text("Files card scroll line", 45),
                monospace: false,
                truncated_at: None,
                total_bytes: 4096,
            },
            revision: 1,
            fingerprint: None,
        },
    );

    state
}

fn mount_shell(
    cx: &mut TestAppContext,
    initial_state: ShellState,
) -> (Entity<SuperappShell>, &mut VisualTestContext, DesktopTestProbe) {
    let probe = DesktopTestProbe::new();
    cx.set_global(probe.clone());
    let (view, vcx) = cx.add_window_view(|window, cx| {
        SuperappShell::new_with_deps(
            window,
            cx,
            ShellDeps::for_test(initial_state, MailRuntimeMode::Disabled),
        )
    });
    vcx.activate_window();
    vcx.simulate_frame();
    (view, vcx, probe)
}

/// Dispatches a rapid burst of keystrokes inside ONE `cx.update` closure before any explicit test
/// `simulate_frame()`, matching production GPUI dirty-redraw behavior on immediate open-then-key!
fn dispatch_keys_burst(cx: &mut VisualTestContext, keys: &[&str]) {
    cx.update(|window, cx| {
        for &k in keys {
            let ks = Keystroke::parse(k).unwrap_or_else(|e| panic!("invalid keystroke '{k}': {e}"));
            window.dispatch_keystroke(ks, cx);
        }
    });
}

/// Strict FULL-CONTAINMENT check inside the effective clipped viewport (`bounds.intersect(&clip_bounds)`).
/// A row that is merely 1px peeking or clipped off-camera FAILS!
fn assert_cursor_row_fully_contained_in_viewport(
    probe: &DesktopTestProbe,
    panel_id: PanelId,
    expected_cursor_idx: usize,
    label: &str,
) {
    let snap = probe.snapshot();
    let vp = snap
        .list_viewports
        .get(&panel_id)
        .unwrap_or_else(|| panic!("[{label}] missing probed list_viewport for {panel_id:?}"));
    let vp_w: f32 = vp.size.width.into();
    let vp_h: f32 = vp.size.height.into();
    assert!(
        vp_w >= 120.0 && vp_h >= 120.0,
        "[{label}] effective clipped list viewport collapsed: {vp_w}x{vp_h}"
    );
    let rows = snap
        .list_rows
        .get(&panel_id)
        .unwrap_or_else(|| panic!("[{label}] missing probed list_rows for {panel_id:?}"));
    let cursor_row = rows
        .iter()
        .find(|r| r.index == expected_cursor_idx && r.is_cursor)
        .unwrap_or_else(|| {
            panic!(
                "[{label}] cursor row index={expected_cursor_idx} not rendered in visible range! rendered={:?}",
                rows.iter().map(|r| (r.index, r.is_cursor)).collect::<Vec<_>>()
            )
        });
    let row_top: f32 = cursor_row.bounds.origin.y.into();
    let row_h: f32 = cursor_row.bounds.size.height.into();
    let row_bottom = row_top + row_h;
    let vp_top: f32 = vp.origin.y.into();
    let vp_bottom: f32 = (vp.origin.y + vp.size.height).into();
    assert!(
        row_h >= 18.0,
        "[{label}] cursor row {expected_cursor_idx} collapsed to height={row_h}"
    );
    // Strict full vertical containment (1.5px float tolerance for subpixel rounding)
    assert!(
        row_top >= vp_top - 1.5 && row_bottom <= vp_bottom + 1.5,
        "[{label}] cursor row {expected_cursor_idx} ({row_top:.1}..{row_bottom:.1}) NOT fully contained in effective clipped viewport ({vp_top:.1}..{vp_bottom:.1})!"
    );
    let visible_clip = cursor_row.bounds.intersect(&cursor_row.clip_bounds);
    let vis_h: f32 = visible_clip.size.height.into();
    assert!(
        vis_h >= row_h - 2.0,
        "[{label}] cursor row {expected_cursor_idx} clipped by ancestor mask: visible_h={vis_h:.1} < row_h={row_h:.1}"
    );
}

#[gpui::test]
fn scroll_listview_keyboard_arrow_page_home_end_and_real_row_bounds(cx: &mut TestAppContext) {
    let (shell, cx, probe) = mount_shell(cx, build_overflowing_workspace_state(1000));
    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());

    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 0, "initial row 0");

    for _ in 0..25 {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&inbox_pid]
            .list_state()
            .unwrap()
            .cursor_index),
        25
    );
    let (off_y, max_h) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));
    assert!(max_h > 1000.0, "expected max_h > 1000, got {max_h}");
    assert!(off_y < -100.0, "expected off_y < -100, got {off_y}");
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 25, "after 25x down");

    cx.simulate_keystrokes("pagedown");
    cx.simulate_frame();
    let cursor_pgdn = shell.read_with(cx, |s, _| {
        s.state().panels[&inbox_pid].list_state().unwrap().cursor_index
    });
    assert!(cursor_pgdn > 25);
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, cursor_pgdn, "after pagedown");

    cx.simulate_keystrokes("end");
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&inbox_pid]
            .list_state()
            .unwrap()
            .cursor_index),
        999
    );
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 999, "after end");

    cx.simulate_keystrokes("home");
    cx.simulate_frame();
    let (off_home, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));
    assert!(off_home.abs() < 1.0, "Home must reset offset to 0, got {off_home}");
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 0, "after home");

    cx.simulate_keystrokes("j j j k");
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&inbox_pid]
            .list_state()
            .unwrap()
            .cursor_index),
        2
    );
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 2, "after j/k");
}

#[gpui::test]
fn scroll_listview_filter_1000_to_2_to_0_to_1000_and_hidden_marks_cap(cx: &mut TestAppContext) {
    let mut state = build_overflowing_workspace_state(1000);
    let inbox_pid = state.focused_panel_id().unwrap();
    for i in 10..110 {
        state.toggle_listview_mark_key(inbox_pid, &format!("fm:test:t:{i:04}"));
    }
    let (shell, cx, probe) = mount_shell(cx, state);

    shell.update(cx, |s, cx| {
        s.state_mut().set_list_filter_text(inbox_pid, "NEEDLE".into());
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();

    let vp = probe
        .snapshot()
        .list_viewports
        .get(&inbox_pid)
        .copied()
        .expect("viewport must still exist with 100 hidden marks");
    let vp_h: f32 = vp.size.height.into();
    assert!(vp_h >= 200.0, "100 hidden marks crushed list viewport: {vp_h}");
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 0, "filtered to 2 rows");

    shell.update(cx, |s, cx| {
        s.state_mut()
            .set_list_filter_text(inbox_pid, "ZZZ_NO_MATCHES_999".into());
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("down up pagedown pageup home end");
    cx.simulate_frame();

    shell.update(cx, |s, cx| {
        s.state_mut().list_filter_clear(inbox_pid);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("down down down");
    cx.simulate_frame();
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 3, "restored 1000 rows");

    cx.simulate_keystrokes("/");
    cx.simulate_frame();
    assert!(shell.read_with(cx, |s, _| s.state().is_focused_filter_active()));
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();
    assert!(!shell.read_with(cx, |s, _| s.state().is_focused_filter_active()));
    cx.simulate_keystrokes("j");
    cx.simulate_frame();
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 4, "after blur + j");
}

#[gpui::test]
fn scroll_true_open_then_key_without_intermediate_draw_and_resize(cx: &mut TestAppContext) {
    let (shell, cx, probe) = mount_shell(cx, build_overflowing_workspace_state(200));
    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());

    // 1. Rapid single-update open-then-key burst before explicit test frame:
    //    Launcher opens AND immediately moves selection down 12 items!
    dispatch_keys_burst(
        cx,
        &["cmd-k", "pagedown", "pagedown", "down"],
    );
    cx.simulate_frame();
    assert_eq!(shell.read_with(cx, |s, _| s.state().overlay), OverlayMode::Launcher);
    assert!(
        shell.read_with(cx, |s, _| s.state().launcher_selected) >= 10,
        "burst keys in single update must move launcher selection"
    );
    let (l_off, l_max) = shell.read_with(cx, |s, _| s.launcher_scroll_offset());
    assert!(l_max > 50.0 && l_off < -20.0, "launcher must scroll on burst open+keys: off={l_off}, max={l_max}");
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();

    // 2. Rapid single-update open-Help + scroll (verifying first-key `max_offset == 0` guard!):
    dispatch_keys_burst(cx, &["?", "down", "pagedown"]);
    cx.simulate_frame();
    assert_eq!(shell.read_with(cx, |s, _| s.state().overlay), OverlayMode::Help);
    let (h_off, h_max) = shell.read_with(cx, |s, _| s.help_scroll_offset());
    assert!(
        h_max > 100.0 && h_off < -100.0,
        "Help opened and immediately scrolled BEFORE first layout must NOT swallow keypress (off={h_off}, max={h_max})!"
    );
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();

    // 3. Resize smaller (900x540) and verify strict full-containment visibility!
    cx.simulate_resize(size(px(900.0), px(540.0)));
    cx.simulate_frame();
    for _ in 0..20 {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_frame();
    assert_cursor_row_fully_contained_in_viewport(&probe, inbox_pid, 20, "after resize 900x540");
}

#[gpui::test]
fn scroll_overlays_overview_and_sidebar_assert_live_offsets_and_unchanged_background(
    cx: &mut TestAppContext,
) {
    let mut state = build_overflowing_workspace_state(60);
    // Add 22 more loci so Overview (25 loci total = 7 rows of 4 cols) overflows vertically at 1280x560
    // AND Launcher has >30 items!
    for i in 0..22 {
        state.launch_into_new_locus(PanelKey::new("sql.tables", format!("local-{i}")));
    }
    state.switch_locus_index(0);
    let (shell, cx, probe) = mount_shell(cx, state);
    // Use compact 1280x560 window so ContextInspector, Help, History, Launcher & Overview all overflow!
    cx.simulate_resize(size(px(1280.0), px(560.0)));
    cx.simulate_frame();

    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let bg_cursor_before = shell.read_with(cx, |s, _| {
        s.state().panels[&inbox_pid].list_state().unwrap().cursor_index
    });
    let (bg_off_before, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));

    // 1. Exhaustively test EVERY OverlayMode with real live-handle offset assertions!
    for mode in [
        OverlayMode::None,
        OverlayMode::Help,
        OverlayMode::ContextInspector,
        OverlayMode::History,
        OverlayMode::Launcher,
    ] {
        let class = classify_overlay(mode);
        shell.update(cx, |s, cx| {
            s.state_mut().overlay = mode;
            s.notify_state_changed_now(cx);
        });
        cx.simulate_frame();

        match (mode, class) {
            (OverlayMode::None, OverlayScrollClass::None) => {}
            (OverlayMode::Help, OverlayScrollClass::ScrollableSheet) => {
                let (y0, max_h) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                assert!(max_h > 100.0, "Help sheet must overflow; max_h={max_h}");
                assert!(y0.abs() < 1.0);
                // Verify each individual scroll shortcut independently from a known position!
                for key in ["down", "pagedown", "space", "ctrl-d"] {
                    cx.simulate_keystrokes("home");
                    cx.simulate_frame();
                    cx.simulate_keystrokes(key);
                    cx.simulate_frame();
                    let (y_after, _) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                    assert!(
                        y_after < -10.0,
                        "Help shortcut '{key}' must independently scroll downward from 0; got {y_after}"
                    );
                }
                cx.simulate_keystrokes("end");
                cx.simulate_frame();
                let (y_end, max_end) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                assert!(
                    (y_end + max_end).abs() < 2.0,
                    "Help End must clamp to -max ({max_end}), got {y_end}"
                );
                for key in ["up", "pageup", "shift-space", "ctrl-u"] {
                    cx.simulate_keystrokes("end");
                    cx.simulate_frame();
                    let (start_y, _) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                    cx.simulate_keystrokes(key);
                    cx.simulate_frame();
                    let (y_after, _) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                    assert!(
                        y_after > start_y + 10.0,
                        "Help shortcut '{key}' must independently scroll upward from {start_y}; got {y_after}"
                    );
                }
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
                let (y_home, _) = shell.read_with(cx, |s, _| s.help_scroll_offset());
                assert!(y_home.abs() < 1.0, "Help Home must return to 0, got {y_home}");
            }
            (OverlayMode::ContextInspector, OverlayScrollClass::ScrollableSheet) => {
                // Shrink briefly to 360px height so ContextInspector sheet is guaranteed to overflow!
                cx.simulate_resize(size(px(1280.0), px(360.0)));
                cx.simulate_frame();
                let (y0, max_h) = shell.read_with(cx, |s, _| s.context_scroll_offset());
                assert!(
                    max_h > 40.0,
                    "ContextInspector sheet must overflow at 360px height; max_h={max_h}"
                );
                assert!(y0.abs() < 1.0);
                cx.simulate_keystrokes("down pagedown");
                cx.simulate_frame();
                let (y1, _) = shell.read_with(cx, |s, _| s.context_scroll_offset());
                assert!(y1 < -30.0, "ContextInspector must scroll down; y1={y1}");
                cx.simulate_keystrokes("end");
                cx.simulate_frame();
                let (y_end, max_end) = shell.read_with(cx, |s, _| s.context_scroll_offset());
                assert!(
                    (y_end + max_end).abs() < 2.0,
                    "ContextInspector End must clamp to -max ({max_end}), got {y_end}"
                );
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
                let (y_home, _) = shell.read_with(cx, |s, _| s.context_scroll_offset());
                assert!(y_home.abs() < 1.0);
                cx.simulate_resize(size(px(1280.0), px(560.0)));
                cx.simulate_frame();
            }
            (OverlayMode::History, OverlayScrollClass::ScrollableList) => {
                let (_, max_h) = shell.read_with(cx, |s, _| s.history_scroll_offset());
                assert!(max_h > 100.0, "History overlay with 35 entries must overflow; max_h={max_h}");
                cx.simulate_keystrokes("end");
                cx.simulate_frame();
                let sel_end = shell.read_with(cx, |s, _| s.history_selected());
                let (y_end, _) = shell.read_with(cx, |s, _| s.history_scroll_offset());
                assert!(sel_end >= 30, "History End must select last entry; got {sel_end}");
                assert!(y_end < -80.0, "History End must scroll list handle; got {y_end}");
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
                assert_eq!(shell.read_with(cx, |s, _| s.history_selected()), 0);
                let (y_home, _) = shell.read_with(cx, |s, _| s.history_scroll_offset());
                assert!(y_home.abs() < 1.0, "History Home must reset scroll to 0; got {y_home}");
            }
            (OverlayMode::Launcher, OverlayScrollClass::ScrollableList) => {
                let (_, max_h) = shell.read_with(cx, |s, _| s.launcher_scroll_offset());
                assert!(max_h > 100.0, "Launcher with >25 items must overflow; max_h={max_h}");
                cx.simulate_keystrokes("cmd-down");
                cx.simulate_frame();
                let sel_end = shell.read_with(cx, |s, _| s.state().launcher_selected);
                let (y_end, _) = shell.read_with(cx, |s, _| s.launcher_scroll_offset());
                assert!(sel_end >= 20, "Launcher Cmd+Down must jump to last item; got {sel_end}");
                assert!(y_end < -80.0, "Launcher Cmd+Down must scroll list handle; got {y_end}");
                cx.simulate_keystrokes("cmd-up");
                cx.simulate_frame();
                assert_eq!(shell.read_with(cx, |s, _| s.state().launcher_selected), 0);
                let (y_home, _) = shell.read_with(cx, |s, _| s.launcher_scroll_offset());
                assert!(y_home.abs() < 1.0, "Launcher Cmd+Up must reset scroll to 0; got {y_home}");
            }
            _ => unreachable!(),
        }

        // Background panel cursor & scroll offset MUST remain untouched while overlay handles keys!
        assert_eq!(
            shell.read_with(cx, |s, _| s.state().panels[&inbox_pid]
                .list_state()
                .unwrap()
                .cursor_index),
            bg_cursor_before,
            "overlay {mode:?} leaked keys to background ListView cursor!"
        );
        let (bg_off_after, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));
        assert!(
            (bg_off_after - bg_off_before).abs() < 1.0,
            "overlay {mode:?} leaked scroll to background ListView!"
        );
    }

    shell.update(cx, |s, cx| {
        s.state_mut().overlay = OverlayMode::None;
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();

    // 2. Overview vertical scrolling with 25 loci!
    cx.simulate_keystrokes("cmd-o");
    cx.simulate_frame();
    assert!(shell.read_with(cx, |s, _| s.state().overview_open));
    assert_eq!(shell.read_with(cx, |s, _| s.overview_scroll_y()), 0.0);
    cx.simulate_keystrokes("end");
    cx.simulate_frame();
    let ov_end_y = shell.read_with(cx, |s, _| s.overview_scroll_y());
    let ov_end_locus = shell.read_with(cx, |s, _| s.state().active_locus);
    assert!(ov_end_locus >= 24, "Overview End must jump to last locus; got {ov_end_locus}");
    assert!(
        ov_end_y > 50.0,
        "Overview End with 25 loci must advance overview_scroll_y! got {ov_end_y}"
    );
    cx.simulate_keystrokes("home");
    cx.simulate_frame();
    assert_eq!(shell.read_with(cx, |s, _| s.state().active_locus), 0);
    assert_eq!(shell.read_with(cx, |s, _| s.overview_scroll_y()), 0.0);
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();
    assert!(!shell.read_with(cx, |s, _| s.state().overview_open));

    // 3. Sidebar ListView scrolling (40 SQL tables inside right sidebar, main stage untouched!)
    shell.update(cx, |s, cx| {
        s.state_mut().switch_locus_index(0);
        s.state_mut().set_sidebar_open(true);
        s.state_mut()
            .launch_into_sidebar(PanelKey::new("sql.tables", "all"), true);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    let sb_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    assert_ne!(sb_pid, inbox_pid);
    for _ in 0..25 {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&sb_pid]
            .list_state()
            .unwrap()
            .cursor_index),
        25
    );
    let (sb_off, sb_max) = shell.read_with(cx, |s, _| s.list_scroll_offset(sb_pid));
    assert!(sb_max > 200.0 && sb_off < -100.0, "sidebar ListView must scroll: off={sb_off}, max={sb_max}");
    assert_cursor_row_fully_contained_in_viewport(&probe, sb_pid, 25, "sidebar 25x down");
    cx.simulate_keystrokes("end");
    cx.simulate_frame();
    assert_cursor_row_fully_contained_in_viewport(&probe, sb_pid, 39, "sidebar end");
    cx.simulate_keystrokes("home");
    cx.simulate_frame();
    let (sb_home, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(sb_pid));
    assert!(sb_home.abs() < 1.0);
    assert_cursor_row_fully_contained_in_viewport(&probe, sb_pid, 0, "sidebar home");
    // Main panel untouched!
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&inbox_pid]
            .list_state()
            .unwrap()
            .cursor_index),
        bg_cursor_before
    );
}

#[gpui::test]
fn scroll_runtime_coverage_for_all_14_panel_state_variants(cx: &mut TestAppContext) {
    let (shell, cx, probe) = mount_shell(cx, build_overflowing_workspace_state(45));

    // Seeded panel keys covering EVERY SINGLE ONE of the 14 real PanelState variants!
    let all_panels: Vec<(PanelKey, PanelScrollClass, f32)> = vec![
        // 7 ListView variants
        (PanelKey::new("mail.inbox", "inbox"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("mail.accounts", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("sql.tables", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("sql.query", "tbl_00"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("agent.sessions", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("system.effects", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("system.history", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("custom.panels", "all"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("notes.list", "active"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("rss.articles", ""), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("rss.feeds", ""), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("files.dir", "~/scroll_dir"), PanelScrollClass::ListView, 640.0),
        // ScrollableDocument variants
        (PanelKey::new("mail.thread", "fm:test:t:0000"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("mail.draft", "draft:draft-scroll-00"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("mail.account_setup", "fastmail"), PanelScrollClass::ScrollableDocument, 280.0),
        (PanelKey::new("sql.row", "tbl_00:0"), PanelScrollClass::ScrollableDocument, 420.0),
        (PanelKey::new("agent.session", "ag-00"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("system.effect_detail", "1"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("agent.settings", "anthropic"), PanelScrollClass::ScrollableDocument, 280.0),
        (PanelKey::new("custom.panel_detail", "scroll-panel-00"), PanelScrollClass::ScrollableDocument, 420.0),
        (PanelKey::new("custom.scroll-panel-00", ""), PanelScrollClass::ScrollableDocument, 420.0),
        (PanelKey::new("system.sync", "overview"), PanelScrollClass::ScrollableDocument, 280.0),
        (PanelKey::new("notes.editor", "note-scroll-00"), PanelScrollClass::ScrollableDocument, 480.0),
        // Terminal surface (edge-to-edge non-scrolling outer body; VT owns vertical scrollback)
        (PanelKey::new("terminal.session", "new"), PanelScrollClass::TerminalSurface, 480.0),
        // Shared Accounts + Calendar variants
        (PanelKey::new("accounts.detail", "fm:acc00@example.com"), PanelScrollClass::ScrollableDocument, 240.0),
        (PanelKey::new("calendar.grid", "default"), PanelScrollClass::SpatialGrid, 480.0),
        (PanelKey::new("calendar.agenda", "upcoming"), PanelScrollClass::ListView, 640.0),
        (PanelKey::new("calendar.month", "current"), PanelScrollClass::SpatialGrid, 380.0),
        (PanelKey::new("calendar.event", "ev-scroll-00"), PanelScrollClass::ScrollableDocument, 420.0),
        (PanelKey::new("calendar.draft", "new"), PanelScrollClass::ScrollableDocument, 320.0),
        (PanelKey::new("calendar.availability", "avail-scroll-00"), PanelScrollClass::ScrollableDocument, 300.0),
        (PanelKey::new("calendar.sources", "all"), PanelScrollClass::ListView, 640.0),
        // RSS Reader variants
        (PanelKey::new("rss.article", "rss-art-00"), PanelScrollClass::ScrollableDocument, 640.0),
        (PanelKey::new("rss.add_feed", ""), PanelScrollClass::ScrollableDocument, 280.0),
        (PanelKey::new("rss.import", ""), PanelScrollClass::ScrollableDocument, 280.0),
        (PanelKey::new("files.card", "~/scroll_dir/file_00.txt"), PanelScrollClass::ScrollableDocument, 420.0),
    ];

    let mut seen_slots = HashSet::new();

    for (key, expected_class, win_h) in all_panels {
        let label = format!("{}:{}", key.kind, key.arg);
        cx.simulate_resize(size(px(1280.0), px(win_h)));
        shell.update(cx, |s, cx| {
            s.state_mut().launch_into_new_locus(key.clone());
            if key.kind == "custom.scroll-panel-00"
                && let Some(pid) = s.state().focused_panel_id()
            {
                let items: Vec<superapp_core::CustomUiNode> = (0..30)
                    .map(|i| {
                        superapp_core::CustomUiNode::leaf(superapp_core::CustomNodeKind::Text {
                            text: format!(
                                "Custom panel line {i:02} — verifying real vertical scroll overflow inside Brick::Custom."
                            ),
                            selectable: true,
                        })
                    })
                    .collect();
                s.state_mut()
                    .apply_custom_panel_snapshot(superapp_core::CustomPanelSnapshot {
                        panel_id: pid.0,
                        slug: "scroll-panel-00".into(),
                        arg: String::new(),
                        generation: 1,
                        version: 1,
                        title: "Custom Scroll Panel #00".into(),
                        about: "Scroll matrix fixture".into(),
                        width_units: 6,
                        bricks: vec![superapp_core::CustomPanelBrick::Custom(
                            superapp_core::CustomUiNode::container(
                                superapp_core::CustomNodeKind::Column,
                                superapp_core::CustomStyle {
                                    gap_px: 8,
                                    ..Default::default()
                                },
                                items,
                            ),
                        )],
                        actions: Vec::new(),
                        sql_queries: Vec::new(),
                        error: None,
                    });
            } else if key.kind == "rss.add_feed"
                && let Some(pid) = s.state().focused_panel_id()
                && let Some(PanelState::RssAddFeed { status, .. }) =
                    s.state_mut().panels.get_mut(&pid).map(|p| &mut p.state)
            {
                *status = long_text("Discovery status detail", 12);
            } else if key.kind == "rss.import"
                && let Some(pid) = s.state().focused_panel_id()
                && let Some(PanelState::RssImport { status, .. }) =
                    s.state_mut().panels.get_mut(&pid).map(|p| &mut p.state)
            {
                *status = long_text("OPML import summary detail", 12);
            }
            s.notify_state_changed_now(cx);
        });
        cx.simulate_frame();

        let (pid, actual_class, slot) = shell.read_with(cx, |s, _| {
            let pid = s.state().focused_panel_id().unwrap();
            let st = &s.state().panels[&pid].state;
            let (cls, slot) = classify_panel_state(st);
            (pid, cls, slot)
        });
        assert_eq!(actual_class, expected_class, "[{label}] mismatched scroll class");
        seen_slots.insert(slot);

        match expected_class {
            PanelScrollClass::ListView => {
                let (_, max_h) = shell.read_with(cx, |s, _| s.list_scroll_offset(pid));
                assert!(
                    max_h > 100.0,
                    "[{label}] ListView must overflow vertically; got max_h={max_h}"
                );
                for _ in 0..20 {
                    cx.simulate_keystrokes("down");
                }
                cx.simulate_frame();
                let (off_20, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(pid));
                assert!(off_20 < -50.0, "[{label}] 20x down must scroll; got {off_20}");
                assert_cursor_row_fully_contained_in_viewport(&probe, pid, 20, &label);
                cx.simulate_keystrokes("end");
                cx.simulate_frame();
                let last_idx = shell.read_with(cx, |s, _| {
                    s.state().panels[&pid].list_state().unwrap().cursor_index
                });
                assert!(last_idx >= 30, "[{label}] End must move to last row; got {last_idx}");
                assert_cursor_row_fully_contained_in_viewport(&probe, pid, last_idx, &format!("{label} end"));
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
                let (off_home, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(pid));
                assert!(off_home.abs() < 1.0, "[{label}] Home must reset offset to 0; got {off_home}");
                assert_cursor_row_fully_contained_in_viewport(&probe, pid, 0, &format!("{label} home"));
            }
            PanelScrollClass::ScrollableDocument => {
                // Ensure text editor isn't focused so navigation keys scroll the panel cleanly
                cx.simulate_keystrokes("escape");
                cx.simulate_frame();
                let (y0, max_h) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                assert!(y0.abs() < 1.0, "[{label}] initial offset should be 0, got {y0}");
                assert!(
                    max_h > 40.0,
                    "[{label}] ScrollableDocument must overflow vertically at h={win_h}; got max_h={max_h}"
                );
                // Assert EVERY individual scroll shortcut independently from a known position so
                // removing ANY single key handler fails immediately!
                for key in ["down", "pagedown", "space", "ctrl-d"] {
                    cx.simulate_keystrokes("home");
                    cx.simulate_frame();
                    cx.simulate_keystrokes(key);
                    cx.simulate_frame();
                    let (y_after, _) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                    assert!(
                        y_after < -10.0,
                        "[{label}] shortcut '{key}' must independently scroll down from 0; got {y_after}"
                    );
                }
                cx.simulate_keystrokes("end");
                cx.simulate_frame();
                let (y_end, max_end) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                assert!(
                    (y_end + max_end).abs() < 2.0,
                    "[{label}] End must clamp to -max ({max_end}), got {y_end}"
                );
                for key in ["up", "pageup", "shift-space", "ctrl-u"] {
                    cx.simulate_keystrokes("end");
                    cx.simulate_frame();
                    let (start_y, _) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                    cx.simulate_keystrokes(key);
                    cx.simulate_frame();
                    let (y_after, _) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                    assert!(
                        y_after > start_y + 10.0,
                        "[{label}] shortcut '{key}' must independently scroll up from {start_y}; got {y_after}"
                    );
                }
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
                let (y_home, _) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                assert!(
                    y_home.abs() < 1.0,
                    "[{label}] Home must reset scroll to 0, got {y_home}"
                );
            }
            PanelScrollClass::TerminalSurface => {
                // Terminal body MUST NOT be wrapped in an outer scrolling container (no double scroll).
                let (y0, max_h) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                assert!(
                    y0.abs() < 1.0 && max_h <= 1.0,
                    "[{label}] Terminal outer panel must not double-scroll: y0={y0}, max_h={max_h}"
                );
            }
            PanelScrollClass::SpatialGrid => {
                // Spatial Calendar surfaces use j/k/arrows for event/day stepping and
                // pagedown/space/ctrl-d/end/home for vertical scrolling!
                cx.simulate_keystrokes("escape");
                cx.simulate_frame();
                let (y0, max_h) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                assert!(y0.abs() < 1.0, "[{label}] initial offset should be 0, got {y0}");
                assert!(
                    max_h > 40.0,
                    "[{label}] SpatialGrid must overflow vertically at h={win_h}; got max_h={max_h}"
                );
                for key in ["pagedown", "space", "ctrl-d"] {
                    cx.simulate_keystrokes("home");
                    cx.simulate_frame();
                    cx.simulate_keystrokes(key);
                    cx.simulate_frame();
                    let (y_after, _) = shell.read_with(cx, |s, _| s.panel_scroll_offset(pid));
                    assert!(
                        y_after < -10.0,
                        "[{label}] shortcut '{key}' must scroll SpatialGrid down; got {y_after}"
                    );
                }
                cx.simulate_keystrokes("home");
                cx.simulate_frame();
            }
        }
    }

    let expected_slots: HashSet<usize> = PANEL_STATE_VARIANT_SLOTS.into_iter().collect();
    assert_eq!(
        seen_slots, expected_slots,
        "runtime scroll matrix MUST mount and verify EVERY PanelState variant slot!"
    );
}

#[gpui::test]
fn help_modal_blocks_wheel_scroll_leak_focuses_search_and_footer_wraps_when_narrow(
    cx: &mut TestAppContext,
) {
    let (shell, cx, probe) = mount_shell(cx, build_overflowing_workspace_state(45));
    cx.simulate_resize(size(px(1280.0), px(720.0)));
    cx.simulate_frame();

    // 1. Wide desktop window with deduplicated Focused MailInbox + Preview MailThread fits cleanly on 1 line,
    //    while narrower widths wrap onto a 2nd line instead of clipping — with panels strictly above the footer!
    cx.simulate_resize(size(px(1440.0), px(720.0)));
    cx.simulate_frame();
    let single_line_h: f32 = probe
        .snapshot()
        .footer_bounds
        .expect("wide footer bounds should be probed")
        .size
        .height
        .into();
    assert!(
        single_line_h <= 46.0,
        "deduplicated Focused+Preview footer at 1440px should fit cleanly on 1 line (~42px), got {single_line_h}px"
    );

    cx.simulate_resize(size(px(760.0), px(720.0)));
    cx.simulate_frame();
    let wrapped_footer = probe
        .snapshot()
        .footer_bounds
        .expect("wrapped footer bounds should be probed");
    let wrapped_footer_h: f32 = wrapped_footer.size.height.into();
    assert!(
        (62.0..=115.0).contains(&wrapped_footer_h),
        "narrow Focused+Preview footer at 760px must wrap cleanly onto multiple lines (>= 62px), got {wrapped_footer_h}px"
    );
    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let list_vp = probe
        .snapshot()
        .list_viewports
        .get(&inbox_pid)
        .copied()
        .expect("focused inbox viewport should be probed");
    let list_bottom: f32 = list_vp.bottom().into();
    let footer_top: f32 = wrapped_footer.top().into();
    assert!(
        list_bottom <= footer_top - 4.0,
        "focused panel viewport bottom ({list_bottom}) must stay strictly above wrapped footer top ({footer_top})!"
    );

    // Restore standard viewport for modal wheel-scroll & Help search checks.
    cx.simulate_resize(size(px(1280.0), px(560.0)));
    cx.simulate_frame();

    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let (bg_y0, bg_max) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));
    assert!(bg_max > 200.0, "background MailInbox must be scrollable");
    assert!(bg_y0.abs() < 1.0);

    // 2. Open Help via `?`: search field is immediately focused!
    cx.simulate_keystrokes("?");
    cx.simulate_frame();
    assert_eq!(shell.read_with(cx, |s, _| s.state().overlay), OverlayMode::Help);
    assert_eq!(shell.read_with(cx, |s, _| s.help_query().to_string()), "");

    // 3. Real ScrollWheelEvent over the Help modal center (directly above the scrollable focused MailInbox!):
    //    Help modal MUST scroll AND the underlying MailInbox MUST NOT move by a single pixel!
    let (help_y0, help_max) = shell.read_with(cx, |s, _| s.help_scroll_offset());
    assert!(help_max > 100.0, "Help modal must overflow vertically");
    assert!(help_y0.abs() < 1.0);

    cx.simulate_event(ScrollWheelEvent {
        position: point(px(420.0), px(280.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-180.0))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
    });
    cx.simulate_frame();

    let (help_y1, _) = shell.read_with(cx, |s, _| s.help_scroll_offset());
    let (bg_y1, _) = shell.read_with(cx, |s, _| s.list_scroll_offset(inbox_pid));
    assert!(
        help_y1 < -40.0,
        "wheel scroll over Help modal must scroll Help body; got {help_y1}"
    );
    assert!(
        (bg_y1 - bg_y0).abs() < 0.5,
        "wheel scroll over Help modal MUST NOT leak to focused panel underneath! bg moved from {bg_y0} to {bg_y1}"
    );

    // 4. Typing immediately filters the focused-by-open Help search bar, and Escape clears query before closing!
    cx.simulate_keystrokes("t r a s h");
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.help_query().to_string()),
        "trash",
        "typing right after opening Help must enter the focused-by-open search field"
    );
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().overlay),
        OverlayMode::Help,
        "first Escape with non-empty Help search query must clear search and keep Help open"
    );
    assert_eq!(shell.read_with(cx, |s, _| s.help_query().to_string()), "");

    cx.simulate_keystrokes("escape");
    cx.simulate_frame();
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().overlay),
        OverlayMode::None,
        "second Escape with empty Help search query must close Help"
    );
}

#[gpui::test]
fn panel_headers_align_and_compact_right_columns_never_crush(cx: &mut TestAppContext) {
    use superapp_core::{Align, DocBlock, DocMode, InlineSpan, RichDoc};

    let mut state = build_overflowing_workspace_state(20);
    // Lock down GPUI multi-byte UTF-8 `.truncate()` (Cyrillic + long ASCII) so narrow/resize
    // measure passes never slice inside a multi-byte char boundary or clip prematurely.
    state.store.mail.threads[1].subject =
        "Да зачем нам целый ящик? Специальное предложение недели для постоянных покупателей".into();
    state.store.mail.threads[1].snippet =
        "Ну что ж, наша Чёрная пятница сыграла в ящик. В лучшем смысле этого слова — подробности внутри."
            .into();
    state.store.mail.threads[2].subject =
        "Dispatched: Warrior Cats - Die Prophezeiungen beginnen Graphic Novel 3 complete collector edition with bonus artbook and slipcase"
            .into();
    // Give the first thread an Amazon-style `[Logo | Your Orders | Your Account]` header,
    // `[Total | €24.00]` row, a 32x32 loading icon strip, and overflowing body height.
    let rich_doc = RichDoc {
        mode: DocMode::Original,
        fallback_note: None,
        blocks: vec![
            DocBlock::Columns {
                cols: vec![
                    vec![DocBlock::Image {
                        hash: "amz-logo".into(),
                        source_url: None,
                        local_path: None,
                        alt: "Amazon".into(),
                        width: Some(82),
                        height: Some(36),
                        link: None,
                        align: Align::Left,
                        is_avatar: false,
                        failed: false,
                    }],
                    vec![DocBlock::Paragraph {
                        align: Align::Right,
                        truncate: false,
                        spans: vec![
                            InlineSpan::Text {
                                text: "Your Orders".into(),
                                bold: true,
                                italic: false,
                                underline: false,
                                strike: false,
                                code: false,
                                color: None,
                                link: Some("https://amazon.de/orders".into()),
                            },
                            InlineSpan::Text {
                                text: "  |  ".into(),
                                bold: false,
                                italic: false,
                                underline: false,
                                strike: false,
                                code: false,
                                color: None,
                                link: None,
                            },
                            InlineSpan::Text {
                                text: "Your Account".into(),
                                bold: true,
                                italic: false,
                                underline: false,
                                strike: false,
                                code: false,
                                color: None,
                                link: Some("https://amazon.de/account".into()),
                            },
                        ],
                    }],
                ],
            },
            DocBlock::Columns {
                cols: vec![
                    vec![DocBlock::Paragraph {
                        align: Align::Left,
                        truncate: false,
                        spans: vec![InlineSpan::Text {
                            text: "Total".into(),
                            bold: false,
                            italic: false,
                            underline: false,
                            strike: false,
                            code: false,
                            color: None,
                            link: None,
                        }],
                    }],
                    vec![DocBlock::Paragraph {
                        align: Align::Right,
                        truncate: false,
                        spans: vec![InlineSpan::Text {
                            text: "€24.00".into(),
                            bold: true,
                            italic: false,
                            underline: false,
                            strike: false,
                            code: false,
                            color: None,
                            link: None,
                        }],
                    }],
                ],
            },
            DocBlock::Columns {
                cols: vec![
                    vec![DocBlock::Image {
                        hash: "ig-icon".into(),
                        source_url: None,
                        local_path: None,
                        alt: "Instagram".into(),
                        width: Some(32),
                        height: Some(32),
                        link: Some("https://instagram.com".into()),
                        align: Align::Center,
                        is_avatar: false,
                        failed: false,
                    }],
                    vec![DocBlock::Image {
                        hash: "yt-icon".into(),
                        source_url: None,
                        local_path: None,
                        alt: "YouTube".into(),
                        width: Some(32),
                        height: Some(32),
                        link: Some("https://youtube.com".into()),
                        align: Align::Center,
                        is_avatar: false,
                        failed: false,
                    }],
                ],
            },
            DocBlock::Paragraph {
                align: Align::Left,
                truncate: false,
                spans: vec![InlineSpan::Text {
                    text: long_text("Body", 35),
                    bold: false,
                    italic: false,
                    underline: false,
                    strike: false,
                    code: false,
                    color: None,
                    link: None,
                }],
            },
        ],
    };
    state.store.mail.threads[0].messages[0].original_doc = Some(rich_doc);
    let (shell, cx, probe) = mount_shell(cx, state);
    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let thread_pid = shell.read_with(cx, |s, _| s.state().preview_panel_id().unwrap());

    cx.simulate_frame();
    cx.simulate_frame();

    let snap = probe.snapshot();
    let inbox_hdr = snap.header_bounds.get(&inbox_pid).copied().expect("inbox header bounds");
    let thread_hdr = snap.header_bounds.get(&thread_pid).copied().expect("thread header bounds");

    let dy = (f32::from(inbox_hdr.origin.y) - f32::from(thread_hdr.origin.y)).abs();
    assert!(
        dy < 0.5,
        "ListView panel header (y={:?}) and scrollable thread panel header (y={:?}) MUST align vertically (delta={dy}px)",
        inbox_hdr.origin.y,
        thread_hdr.origin.y
    );

    // Every `CompactRight` column ("Your Orders | Your Account" and "€24.00") MUST stay horizontal (width >= 48px, height <= 52px),
    // and compact 32x32 loading icon columns MUST never inflate into vertical text towers (height <= 56px)!
    let thread_cols: Vec<_> = snap
        .rich_column_bounds
        .iter()
        .filter(|(pid, _, _)| *pid == thread_pid)
        .collect();
    assert_eq!(thread_cols.len(), 6, "expected 6 columns across navbar + price + 2 social icons");
    for (_, cid, b) in &thread_cols {
        let w = f32::from(b.size.width);
        let h = f32::from(b.size.height);
        assert!(
            h <= 56.0 && w >= 28.0,
            "column {cid} crushed or inflated vertically! bounds={b:?}"
        );
    }
    let right_cols: Vec<_> = thread_cols
        .iter()
        .filter(|(_, cid, _)| cid.contains("-b0-col1") || cid.contains("-b1-col1"))
        .collect();
    assert_eq!(right_cols.len(), 2, "expected 2 right columns (navbar + price)");
    for (_, cid, b) in right_cols {
        assert!(
            f32::from(b.size.width) >= 48.0 && f32::from(b.size.height) <= 52.0,
            "CompactRight column {cid} crushed vertically! bounds={b:?}"
        );
    }

    // Scrolling the thread panel down via PageDown MUST keep its pinned header aligned with the Inbox header!
    shell.update(cx, |s, cx| {
        s.state_mut().focus_panel(thread_pid);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("pagedown");
    cx.simulate_frame();
    cx.simulate_frame();
    let (scroll_y, max_y) = shell.read_with(cx, |s, _| s.panel_scroll_offset(thread_pid));
    assert!(max_y > 100.0 && scroll_y < -40.0, "thread body must scroll under pinned header: y={scroll_y}, max={max_y}");
    let snap2 = probe.snapshot();
    let inbox_hdr2 = snap2.header_bounds.get(&inbox_pid).copied().unwrap();
    let thread_hdr2 = snap2.header_bounds.get(&thread_pid).copied().unwrap();
    assert!(
        (f32::from(inbox_hdr2.origin.y) - f32::from(thread_hdr2.origin.y)).abs() < 0.5,
        "scrolling thread must keep pinned header aligned with inbox header: inbox={:?}, thread={:?}",
        inbox_hdr2.origin.y,
        thread_hdr2.origin.y
    );
}

#[gpui::test]
fn sentry_weekly_report_rich_layout_renders_columns_charts_and_truncated_rows_cleanly(
    cx: &mut TestAppContext,
) {
    use superapp_core::DocMode;
    use superapp_rich_html::html::{ImageResolver, parse_email_html};

    let html = r##"
    <table class="main" style="max-width:700px;border-radius:4px;border:1px solid #c7d0d4;background-color:#fff;color:#2f2936">
      <tr><td>
        <div class="header" style="border-bottom:1px solid #dee7eb">
          <table style="width:100%"><tr>
            <td width="117px" style="text-align:right">
              <h1><a href="https://sentry.io"><img src="https://s1.sentry-cdn.com/logo.png" width="117px" height="32px" alt="Sentry"></a></h1>
            </td>
            <td style="text-align:right">
              <strong>Weekly Report for Stelaxis</strong><br>
              November 28th, 2026 &#8211; December 5th, 2026
            </td>
          </tr></table>
        </div>
      </td></tr>
      <tr><td>
        <table style="width:100%;border-collapse:collapse;table-layout:fixed;border-style:hidden">
          <tbody><tr>
            <td style="border:1px solid #C4C4C4">
              <h4>Total Issues</h4>
              <h1>66 <span style="border-radius:6px;background-color:#F9F0D2;color:#A45200;padding:2px 8px">&#8593;&#160;144%</span></h1>
              <a href="https://stelaxis.sentry.io/issues/" style="font-weight:bold;color:#4674ca;display:block">View All Issues</a>
              <table class="graph" style="width:100%;table-layout:fixed">
                <tr>
                  <td valign="bottom" style="font-size:0;height:110px;width:14%"><table><tr><td height="110" style="font-size:0;background-color:#7553FF">&#160;</td></tr></table></td>
                  <td valign="bottom" style="font-size:0;height:110px;width:14%"><table><tr><td height="81" style="font-size:0;background-color:#7553FF">&#160;</td></tr></table></td>
                  <td valign="bottom" style="font-size:0;height:110px;width:14%"><table><tr><td height="37" style="font-size:0;background-color:#7553FF">&#160;</td></tr></table></td>
                </tr>
                <tr><td colspan="3" height="1" style="font-size:0;height:1px;background-color:#C0BEC6">&#160;</td></tr>
                <tr><td style="text-align:center">S</td><td style="text-align:center">M</td><td style="text-align:center">T</td></tr>
              </table>
            </td>
            <td style="border:1px solid #C4C4C4">
              <h4>Total Errors</h4>
              <h1>5.7k <span style="border-radius:6px;background-color:#F9F0D2;color:#A45200;padding:2px 8px">&#8593;&#160;15%</span></h1>
              <a href="https://stelaxis.sentry.io/errors/" style="font-weight:bold;color:#4674ca;display:block">View All Errors</a>
              <table class="graph" style="width:100%;table-layout:fixed">
                <tr>
                  <td valign="bottom" style="font-size:0;height:110px;width:14%"><table><tr><td height="110" style="font-size:0;background-color:#7553FF">&#160;</td></tr></table></td>
                  <td valign="bottom" style="font-size:0;height:110px;width:14%"><table><tr><td height="71" style="font-size:0;background-color:#7553FF">&#160;</td></tr></table></td>
                  <td valign="bottom" style="font-size:0;height:110px;width:14%"><table><tr><td height="66" style="font-size:0;background-color:#7553FF">&#160;</td></tr></table></td>
                </tr>
                <tr><td colspan="3" height="1" style="font-size:0;height:1px;background-color:#C0BEC6">&#160;</td></tr>
                <tr><td style="text-align:center">S</td><td style="text-align:center">M</td><td style="text-align:center">T</td></tr>
              </table>
            </td>
          </tr></tbody>
        </table>
        <table class="summary" style="width:100%">
          <thead><tr>
            <th style="width:2em"></th>
            <th style="text-align:left">Project name</th>
            <th style="text-align:right">Errors</th>
            <th style="text-align:right">New<br>Issues</th>
          </tr></thead>
          <tbody><tr>
            <td><span style="background:#7553FF;display:inline-block;height:1em;width:1em">&#160;</span></td>
            <td><a href="https://stelaxis.sentry.io/p" style="font-weight:700;color:#4674ca">elixir</a></td>
            <td style="text-align:right">5.7k</td>
            <td style="text-align:right"><a href="https://stelaxis.sentry.io/n">19</a></td>
          </tr></tbody>
        </table>
        <table class="issue-breakdown" style="width:100%">
          <tr>
            <td style="text-align:left"><h4>Issues Breakdown</h4></td>
            <td style="text-align:right">
              <span class="swatch" style="width:14px;height:14px;display:inline-block;background-color:#EDCA60"></span>New<span> (19)</span>
              <span class="swatch" style="width:14px;height:14px;display:inline-block;background-color:#DAD9DE"></span>Ongoing<span> (45)</span>
            </td>
          </tr>
          <tr>
            <td colspan="2">
              <table style="width:100%"><tr>
                <td width="29%" style="background-color:#EDCA60">&#160;</td>
                <td width="71%" style="background-color:#DAD9DE">&#160;</td>
              </tr></table>
            </td>
          </tr>
        </table>
        <div id="top-issues">
          <h4>Top Issues</h4>
          <div style="display:flex;flex-direction:row;align-items:flex-start">
            <div style="width:10%">3.2k</div>
            <div style="width:65%;min-width:0;overflow:hidden">
              <a href="https://stelaxis.sentry.io/issues/1" style="font-weight:700;color:#4674ca;display:block;text-overflow:ellipsis;white-space:nowrap;overflow:hidden">'Elixir.StelaxisFixLog.Pipeline.Broadway.Producer_0.Client' reconnect aborted</a>
              <div style="display:block;text-overflow:ellipsis;white-space:nowrap;overflow:hidden;max-height:1.2em;color:#80708F">very long multi-line error dump that must truncate to a single clean line without blowing up row height in Superapp desktop</div>
              <div style="color:#80708F">elixir</div>
            </div>
            <span style="background-color:#FEE7E4;color:#D50000;border-radius:8px;margin-left:auto;white-space:nowrap;padding:0 10px">Escalating</span>
          </div>
        </div>
        <div class="footer" style="border-top:1px solid #E7EBEE">
          <a href="https://sentry.io" style="float:right;color:#687276">Home</a>
          <a href="https://sentry.io/settings/" style="color:#687276">Notification Settings</a>
        </div>
      </td></tr>
    </table>
    "##;

    let mut state = build_overflowing_workspace_state(4);
    let parsed = parse_email_html(html, DocMode::Original, &ImageResolver::default());
    state.store.mail.threads[0].messages[0].original_doc = Some(parsed.doc);
    let (_shell, cx, probe) = mount_shell(cx, state);
    let thread_pid = _shell.read_with(cx, |s, _| s.state().preview_panel_id().unwrap());

    cx.simulate_frame();
    cx.simulate_frame();

    let snap = probe.snapshot();
    let cols: Vec<_> = snap
        .rich_column_bounds
        .iter()
        .filter(|(pid, _, _)| *pid == thread_pid)
        .collect();

    // Helper to look up probed bounds by column block suffix (e.g. "-c0-col0").
    let find_col = |suffix: &str| {
        cols.iter()
            .find(|(_, cid, _)| cid.ends_with(suffix))
            .map(|(_, _, b)| *b)
            .unwrap_or_else(|| panic!("missing column {suffix}; got: {cols:#?}"))
    };

    // 1. Header row (c0): logo pinned ~117px on left, date right of logo on same row
    let hdr_l = find_col("-c0-col0");
    let hdr_r = find_col("-c0-col1");
    assert!(
        f32::from(hdr_l.size.width) <= 130.0 && f32::from(hdr_r.origin.x) > f32::from(hdr_l.origin.x) + 100.0,
        "Sentry header logo must stay pinned left (~117px) beside date: left={hdr_l:?}, right={hdr_r:?}"
    );

    // 2. KPI graph deck (c2): Total Issues & Total Errors sit side-by-side (same y, non-overlapping x)
    let kpi_l = find_col("-c2-col0");
    let kpi_r = find_col("-c2-col1");
    assert!(
        (f32::from(kpi_l.origin.y) - f32::from(kpi_r.origin.y)).abs() < 2.0
            && f32::from(kpi_r.origin.x) >= f32::from(kpi_l.origin.x + kpi_l.size.width),
        "Total Issues and Total Errors cards MUST render side-by-side: left={kpi_l:?}, right={kpi_r:?}"
    );

    // 3. Top Issues flex row (c7): 3 horizontal aligned columns [54px count | wide flex middle | right badge], compact height!
    let iss_count = find_col("-c7-col0");
    let iss_body = find_col("-c7-col1");
    let iss_badge = find_col("-c7-col2");
    assert!(
        f32::from(iss_count.size.width) <= 60.0
            && f32::from(iss_body.size.width) >= 180.0
            && f32::from(iss_badge.origin.x) > f32::from(iss_body.origin.x) + 160.0
            && f32::from(iss_body.size.height) <= 92.0,
        "Top Issue row must be horizontal 3-col with truncated body (no multi-line explosion): count={iss_count:?}, body={iss_body:?}, badge={iss_badge:?}"
    );

    // 4. Footer (c9): Notification Settings (left) and Home (right) on one horizontal row
    let ftr_l = find_col("-c9-col0");
    let ftr_r = find_col("-c9-col1");
    assert!(
        (f32::from(ftr_l.origin.y) - f32::from(ftr_r.origin.y)).abs() < 2.0
            && f32::from(ftr_r.origin.x) > f32::from(ftr_l.origin.x) + 100.0,
        "Footer links must sit left/right on same row: left={ftr_l:?}, right={ftr_r:?}"
    );
}

#[gpui::test]
fn draft_discard_shortcuts_work_when_idle_while_typing_on_thread_and_in_drafts_folder(
    cx: &mut TestAppContext,
) {
    use superapp_core::{DraftLifecycle, MailDraftRecord, MailFolder, QuotedRichContent};

    let mut state = build_overflowing_workspace_state(5);
    let tid0 = state.store.mail.threads[0].id.clone();
    state.store.mail.threads[0].has_draft = true;
    let mk_draft = |id: &str, subj: &str, body: &str, thread_id: Option<String>| MailDraftRecord {
        id: id.into(),
        account_id: "fm:test".into(),
        alias_id: "al-1".into(),
        from_address: "me@test.com".into(),
        from_name: "Me".into(),
        remote_draft_id: Some(format!("rem-{id}")),
        remote_thread_id: None,
        thread_id,
        in_reply_to: None,
        references: None,
        to: "alice@example.com".into(),
        cc: String::new(),
        subject: subj.into(),
        body_plain: body.into(),
        include_quoted: false,
        quoted: QuotedRichContent::default(),
        attachments: Vec::new(),
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::SavedServer,
        send_after_ms: None,
        last_error: None,
    };
    state.store.mail.drafts = vec![
        mk_draft("d-idle", "Idle Discard", "hello world", None),
        mk_draft("d-typing", "Typing Discard", "first line\nsecond line", None),
        mk_draft("d-thread", "Thread Draft", "reply body", Some(tid0.clone())),
        mk_draft("d-folder-1", "Folder Draft 1", "body 1", None),
        mk_draft("d-folder-2", "Folder Draft 2", "body 2", None),
    ];

    let (shell, cx, _probe) = mount_shell(cx, state);
    cx.simulate_frame();

    // 1. Focused MailDraft while NOT editing text: `cmd-backspace` MUST discard & close (NOT enter editor)!
    shell.update(cx, |s, cx| {
        s.state_mut().launch_into_new_locus(PanelKey::new("mail.draft", "draft:d-idle"));
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    let idle_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    cx.simulate_keystrokes("cmd-backspace");
    cx.simulate_frame();
    assert!(
        !shell.read_with(cx, |s, _| s.state().panels.contains_key(&idle_pid)),
        "cmd-backspace on unfocused-editor MailDraft must discard and close the draft, not focus editor!"
    );
    assert!(
        shell.read_with(cx, |s, _| !s.state().store.mail.drafts.iter().any(|d| d.id == "d-idle")),
        "discarded draft d-idle must be removed optimistically from store"
    );

    // 2. Focused MailDraft while ACTIVELY editing text:
    //    - `cmd-backspace` deletes to line start (macOS Cocoa standard, draft stays open!)
    //    - `cmd-shift-backspace` discards & closes immediately even while typing!
    shell.update(cx, |s, cx| {
        s.state_mut().launch_into_new_locus(PanelKey::new("mail.draft", "draft:d-typing"));
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    let typing_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    // Enter edit mode on body (Enter enters editor when focused on editable panel with no preview).
    cx.simulate_keystrokes("enter");
    cx.simulate_frame();
    cx.simulate_keystrokes("cmd-backspace");
    cx.simulate_frame();
    assert!(
        shell.read_with(cx, |s, _| s.state().panels.contains_key(&typing_pid)),
        "cmd-backspace while actively typing must delete line, not discard draft"
    );
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels[&typing_pid].editor_text().unwrap().to_string()),
        "first line\n",
        "cmd-backspace while typing must delete to start of current line"
    );
    cx.simulate_keystrokes("cmd-shift-backspace");
    cx.simulate_frame();
    assert!(
        !shell.read_with(cx, |s, _| s.state().panels.contains_key(&typing_pid)),
        "cmd-shift-backspace while actively typing must discard and close draft immediately"
    );
    assert!(
        shell.read_with(cx, |s, _| !s.state().store.mail.drafts.iter().any(|d| d.id == "d-typing"))
    );

    // 3. Focused Inbox with previewed Thread that has an unsent draft: `cmd-shift-backspace` discards the draft!
    shell.update(cx, |s, cx| {
        s.state_mut().switch_locus_index(0);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    assert!(shell.read_with(cx, |s, _| s.state().store.mail.threads[0].has_draft));
    cx.simulate_keystrokes("cmd-shift-backspace");
    cx.simulate_frame();
    assert!(
        shell.read_with(cx, |s, _| !s.state().store.mail.threads[0].has_draft
            && !s.state().store.mail.drafts.iter().any(|d| d.id == "d-thread")),
        "cmd-shift-backspace on Inbox with previewed thread draft must discard the thread draft"
    );

    // 4. Drafts folder: plain `backspace` discards previewed draft and advances preview to next draft!
    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    shell.update(cx, |s, cx| {
        if let Some(p) = s.state_mut().panels.get_mut(&inbox_pid)
            && let superapp_core::PanelState::MailInbox { folder, list } = &mut p.state
        {
            *folder = MailFolder::Drafts;
            list.cursor_index = 0;
            list.cursor_key = Some("d-folder-1".into());
        }
        s.state_mut().open_child_from(
            inbox_pid,
            superapp_core::NavTarget::new("mail.draft", "draft:d-folder-1", "Folder Draft 1"),
            true,
        );
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("backspace");
    cx.simulate_frame();
    assert!(
        shell.read_with(cx, |s, _| !s.state().store.mail.drafts.iter().any(|d| d.id == "d-folder-1")),
        "plain backspace in Drafts folder must discard previewed draft d-folder-1"
    );
    let next_prev_arg = shell.read_with(cx, |s, _| {
        s.state()
            .preview_panel_id()
            .and_then(|pid| s.state().panels.get(&pid))
            .map(|p| p.key.arg.clone())
    });
    assert_eq!(
        next_prev_arg.as_deref(),
        Some("draft:d-folder-2"),
        "discarding in Drafts folder must advance preview to the next draft"
    );
}

#[gpui::test]
fn footer_global_error_pill_stays_single_line_24px_and_consolidates_multiple_errors(
    cx: &mut TestAppContext,
) {
    let mut state = build_overflowing_workspace_state(12);
    state.launch_into_new_locus(superapp_core::PanelKey::new("mail.account_setup", "gmail"));
    let (shell, cx, probe) = mount_shell(cx, state);
    cx.simulate_resize(size(px(1440.0), px(720.0)));
    cx.simulate_frame();

    // 1. Push two raw multiline JSON errors: they consolidate into ONE calm 24px pill and keep
    //    the footer strictly single-line (~42px) with zero vertical overflow!
    shell.update(cx, |s, cx| {
        let eid1 = s.state_mut().effects.push(superapp_core::Effect::MailStartGmailOAuth {
            client_id: Some("cid".into()),
            client_secret: None,
        });
        s.state_mut().apply_mail_effect_outcome(
            Some(eid1),
            false,
            "Google token exchange HTTP 400: {\n  \"error\": \"invalid_request\",\n  \"error_description\": \"client_secret is missing.\"\n}".into(),
        );
        let eid2 = s.state_mut().effects.push(superapp_core::Effect::MailStartGmailOAuth {
            client_id: Some("cid".into()),
            client_secret: None,
        });
        s.state_mut().apply_mail_effect_outcome(
            Some(eid2),
            false,
            "Second multiline error:\nline 2\nline 3 with lots of extra details to trigger ellipsis truncation cleanly".into(),
        );
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();

    let snap = probe.snapshot();
    let footer = snap
        .footer_bounds
        .expect("footer bounds should be probed with error alert visible");
    let footer_top: f32 = footer.top().into();
    let footer_bottom: f32 = footer.bottom().into();
    let footer_h: f32 = footer.size.height.into();
    assert_eq!(
        snap.footer_alert_bounds.len(),
        1,
        "multiple errors must consolidate into one calm footer alert pill"
    );
    let err_pill = snap.footer_alert_bounds[0];
    let err_w: f32 = err_pill.size.width.into();
    let err_h: f32 = err_pill.size.height.into();
    let err_top: f32 = err_pill.top().into();
    let err_bottom: f32 = err_pill.bottom().into();
    assert!(
        (err_h - 24.0).abs() <= 0.5,
        "footer error pill must stay strictly 24px tall (matching footer chips & ? button), got {err_h}px (w={err_w}px)"
    );
    assert!(
        err_w <= 360.0,
        "footer error pill with long message must cap width cleanly with ellipsis (<= 360px), got {err_w}px"
    );
    assert!(
        err_top >= footer_top && err_bottom <= footer_bottom,
        "footer error pill [{err_top}..{err_bottom}] must remain strictly inside footer [{footer_top}..{footer_bottom}]"
    );
    assert!(
        footer_h <= 46.0,
        "footer with consolidated multiline error alert at 1440px must stay single-line (~42px), got {footer_h}px (err_pill={err_w}x{err_h})"
    );

    // 2. Adding an active Undo-Send countdown keeps Undo-Send independently visible alongside
    //    the consolidated error pill, with both pills strictly 24px tall inside the footer.
    shell.update(cx, |s, cx| {
        s.state_mut()
            .apply_pending_send_tick("draft-1".into(), "alice@example.com".into(), 9);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();

    let snap2 = probe.snapshot();
    let footer2 = snap2
        .footer_bounds
        .expect("footer bounds should be probed with error + undo-send visible");
    let footer2_top: f32 = footer2.top().into();
    let footer2_bottom: f32 = footer2.bottom().into();
    assert_eq!(
        snap2.footer_alert_bounds.len(),
        2,
        "active Undo-Send pill must stay visible alongside consolidated error pill"
    );
    for pill in &snap2.footer_alert_bounds {
        let pill_h: f32 = pill.size.height.into();
        let pill_top: f32 = pill.top().into();
        let pill_bottom: f32 = pill.bottom().into();
        assert!(
            (pill_h - 24.0).abs() <= 0.5,
            "every footer alert pill must stay strictly 24px tall, got {pill_h}px"
        );
        assert!(
            pill_top >= footer2_top && pill_bottom <= footer2_bottom,
            "footer alert pill [{pill_top}..{pill_bottom}] must remain strictly inside footer [{footer2_top}..{footer2_bottom}]"
        );
    }
}

#[gpui::test]
fn cmd_plus_and_minus_resize_panel_globally_and_stay_out_of_actions_bar(cx: &mut TestAppContext) {
    let state = ShellState::demo();
    let (shell, cx, _probe) = mount_shell(cx, state);
    cx.simulate_frame();

    let focused_width = |shell: &Entity<SuperappShell>, cx: &mut gpui::VisualTestContext| {
        shell.read_with(cx, |s, _| {
            let fid = s.state().focused_panel_id().unwrap();
            s.state().panels.get(&fid).unwrap().max_width.units()
        })
    };

    let w0 = focused_width(&shell, cx);

    // 1. Plain `-`, `=`, `+` must NOT resize the panel.
    cx.simulate_keystrokes("- = +");
    cx.simulate_frame();
    assert_eq!(focused_width(&shell, cx), w0, "plain -/=|+ must not resize panels");

    // 2. Global `cmd-+` / `cmd-=` widen and `cmd--` narrows on any focused panel.
    cx.simulate_keystrokes("cmd-+");
    cx.simulate_frame();
    assert_eq!(focused_width(&shell, cx), (w0 + 2).min(12));

    cx.simulate_keystrokes("cmd-=");
    cx.simulate_frame();
    assert_eq!(focused_width(&shell, cx), (w0 + 4).min(12));

    cx.simulate_keystrokes("cmd--");
    cx.simulate_frame();
    assert_eq!(focused_width(&shell, cx), (w0 + 2).min(12));

    // 3. Works even while typing in a ListView filter (does not insert `+`/`-` into filter text).
    cx.simulate_keystrokes("/");
    cx.simulate_frame();
    let before_filter_resize = focused_width(&shell, cx);
    cx.simulate_keystrokes("cmd--");
    cx.simulate_frame();
    assert_eq!(focused_width(&shell, cx), before_filter_resize.saturating_sub(2).max(4));
    let filter_text = shell.read_with(cx, |s, _| {
        let fid = s.state().focused_panel_id().unwrap();
        s.state()
            .panels
            .get(&fid)
            .and_then(|p| p.list_state())
            .map(|l| l.filter_text.clone())
            .unwrap_or_default()
    });
    assert!(filter_text.is_empty(), "cmd-- must not insert '-' into active filter");
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();

    // 4. SQL table data & schema views must NOT expose `width.narrow` / `width.widen` in actions bar,
    //    while `cmd-+` / `cmd--` still resize them globally.
    shell.update(cx, |s, cx| {
        s.state_mut()
            .launch_into_new_locus(PanelKey::new("sql.query", "mail_threads"));
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();

    for (mode_label, expected_action_id) in [
        ("sql.query data", "sql.toggle_schema"),
        ("sql.query schema", "sql.copy_schema"),
    ] {
        let footer = shell.read_with(cx, |s, _| s.state().footer_snapshot());
        assert!(
            footer
                .focused_actions
                .iter()
                .any(|a| a.id == expected_action_id),
            "{mode_label} expected action '{expected_action_id}' to be present in actions bar"
        );
        for act in footer
            .focused_actions
            .iter()
            .chain(footer.preview_actions.iter())
        {
            assert!(
                act.id != "width.narrow" && act.id != "width.widen",
                "{mode_label} must not include global width action '{}' in actions bar",
                act.id
            );
        }
        let sql_w0 = focused_width(&shell, cx);
        cx.simulate_keystrokes("cmd-+");
        cx.simulate_frame();
        assert_eq!(focused_width(&shell, cx), (sql_w0 + 2).min(12));
        cx.simulate_keystrokes("cmd--");
        cx.simulate_frame();
        assert_eq!(focused_width(&shell, cx), sql_w0);

        if mode_label == "sql.query data" {
            shell.update(cx, |s, cx| {
                let fid = s.state().focused_panel_id().unwrap();
                s.state_mut().run_panel_action(fid, "sql.toggle_schema");
                s.notify_state_changed_now(cx);
            });
            cx.simulate_frame();
        }
    }
}

#[gpui::test]
fn cmd_shift_f_toggles_fullscreen_restores_width_and_exits_on_child_open(cx: &mut TestAppContext) {
    let state = ShellState::demo();
    let (shell, cx, probe) = mount_shell(cx, state);
    cx.simulate_frame();

    let inbox_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    let orig_width = shell.read_with(cx, |s, _| {
        s.state().panels.get(&inbox_pid).unwrap().max_width.units()
    });
    let snap_normal = probe.snapshot();
    assert_eq!(
        snap_normal.header_bounds.len(),
        2,
        "initial Mail Locus renders Inbox + Thread preview side by side"
    );
    let normal_w: f32 = snap_normal.header_bounds[&inbox_pid].size.width.into();

    // 1. `⇧⌘F` enters Fullscreen: only the focused panel renders, spanning full stage width,
    //    hiding preview actions while preserving saved `max_width`.
    cx.simulate_keystrokes("cmd-shift-f");
    cx.simulate_frame();

    let (is_fs, eff_w, saved_w, has_preview) = shell.read_with(cx, |s, _| {
        let st = s.state();
        (
            st.is_fullscreen(),
            st.effective_panel_width_units(inbox_pid),
            st.panels.get(&inbox_pid).unwrap().max_width.units(),
            st.footer_snapshot().has_preview,
        )
    });
    assert!(is_fs, "cmd-shift-f must enter Fullscreen mode");
    assert_eq!(eff_w, 12);
    assert_eq!(saved_w, orig_width);
    assert!(!has_preview, "preview actions must be hidden while in Fullscreen");

    let snap_fs = probe.snapshot();
    assert_eq!(
        snap_fs.header_bounds.len(),
        1,
        "Fullscreen must render ONLY the solo maximized panel"
    );
    let fs_w: f32 = snap_fs.header_bounds[&inbox_pid].size.width.into();
    assert!(
        fs_w > normal_w + 300.0,
        "Fullscreen header width ({fs_w}px) should expand far beyond normal panel width ({normal_w}px)"
    );

    // 2. Moving cursor (`↓`) updates the hidden preview WITHOUT kicking the user out of Fullscreen.
    cx.simulate_keystrokes("down");
    cx.simulate_frame();
    assert!(
        shell.read_with(cx, |s, _| s.state().is_fullscreen()),
        "moving cursor in a fullscreen list must stay in Fullscreen"
    );

    // 3. `Esc` exits Fullscreen and restores original panel width + side-by-side preview cleanly.
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();
    assert!(!shell.read_with(cx, |s, _| s.state().is_fullscreen()));
    assert_eq!(
        shell.read_with(cx, |s, _| s.state().panels.get(&inbox_pid).unwrap().max_width.units()),
        orig_width
    );
    let snap_restored = probe.snapshot();
    assert_eq!(
        snap_restored.header_bounds.len(),
        2,
        "exiting Fullscreen must restore Inbox + Preview side by side"
    );

    // 4. Option A: re-enter Fullscreen, then press `Enter` to open the selected child ->
    //    exits Fullscreen cleanly and focuses the child beside its parent!
    cx.simulate_keystrokes("cmd-shift-f");
    cx.simulate_frame();
    assert!(shell.read_with(cx, |s, _| s.state().is_fullscreen()));

    cx.simulate_keystrokes("enter");
    cx.simulate_frame();
    let (still_fs, now_focused, restored_inbox_w) = shell.read_with(cx, |s, _| {
        let st = s.state();
        (
            st.is_fullscreen(),
            st.focused_panel_id(),
            st.panels.get(&inbox_pid).unwrap().max_width.units(),
        )
    });
    assert!(!still_fs, "Option A: opening a child panel must exit Fullscreen");
    assert_ne!(now_focused, Some(inbox_pid));
    assert_eq!(restored_inbox_w, orig_width);

    // 5. Manual horizontal pan is preserved identically across Fullscreen enter -> cursor -> Esc exit.
    shell.update(cx, |s, cx| {
        s.state_mut().switch_locus_index(1); // Data Locus has 3 panels (4u + 7u + 5u = 16u > 12u)
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    let initial_cam = shell.read_with(cx, |s, _| s.state().current_locus().camera_x);
    let saved_pan = shell.update(cx, |s, cx| {
        let delta = if initial_cam > 60.0 { -180.0 } else { 180.0 };
        let next = s.state_mut().scroll_stage_by(delta, 1280.0);
        cx.notify();
        next
    });
    cx.simulate_frame();
    assert!(
        (saved_pan - initial_cam).abs() > 50.0,
        "expected manual pan ({saved_pan}) to move away from focus-centered camera ({initial_cam})"
    );

    cx.simulate_keystrokes("cmd-shift-f");
    cx.simulate_frame();
    assert!(shell.read_with(cx, |s, _| s.state().is_fullscreen()));
    cx.simulate_keystrokes("down");
    cx.simulate_frame();
    cx.simulate_keystrokes("escape");
    cx.simulate_frame();
    let restored_pan = shell.read_with(cx, |s, _| s.state().current_locus().camera_x);
    assert!(
        (restored_pan - saved_pan).abs() < 0.5,
        "exiting Fullscreen must restore exact manual pan ({saved_pan}px), got {restored_pan}px"
    );
}

#[gpui::test]
fn send_panel_to_sidebar_preserves_panel_and_text_input_focus(cx: &mut TestAppContext) {
    let (shell, cx, _probe) = mount_shell(cx, ShellState::demo());

    // 1. Non-text child panel in non-empty Main (`[Inbox, Thread]`): `⇧⌘S` keeps focus on Thread in Sidebar.
    let inbox_pid = shell.read_with(cx, |s, _| s.state().loci[0].main.panels[0]);
    cx.simulate_keystrokes("cmd-right");
    cx.simulate_frame();
    let thread_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    assert_ne!(thread_pid, inbox_pid);
    cx.simulate_keystrokes("cmd-shift-s");
    cx.simulate_frame();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.state().focused_panel_id(), Some(thread_pid));
        assert!(s.state().is_focus_in_sidebar());
        assert_eq!(s.state().current_locus().main.panels, vec![inbox_pid]);
        assert_eq!(s.editing_panel(), None);
        assert_eq!(s.active_form_field(), None);
    });

    // 2. Multiline Editor / Agent Composer (`⇧⌘A` opens chat beside Inbox with focused composer):
    //    type "hello", move caret left 2 ("hel|lo"), `⇧⌘S` -> focus & caret stay in composer, typing "x" -> "helxlo".
    shell.update(cx, |s, cx| {
        s.state_mut().focus_panel(inbox_pid);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("cmd-shift-a");
    cx.simulate_frame();
    let chat_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    assert_eq!(shell.read_with(cx, |s, _| s.editing_panel()), Some(chat_pid));
    cx.simulate_keystrokes("h e l l o left left");
    cx.simulate_frame();
    cx.simulate_keystrokes("cmd-shift-s");
    cx.simulate_frame();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.state().focused_panel_id(), Some(chat_pid));
        assert!(s.state().is_focus_in_sidebar());
        assert_eq!(s.editing_panel(), Some(chat_pid));
        assert_eq!(s.state().current_locus().main.panels, vec![inbox_pid]);
    });
    cx.simulate_keystrokes("x");
    cx.simulate_frame();
    let chat_text = shell.read_with(cx, |s, _| {
        s.state().panels[&chat_pid].editor_text().unwrap().to_string()
    });
    assert_eq!(chat_text, "helxlo");

    // 3. Inline `+ Context` picker (`⌘P`) in Agent Chat stays open and focused across `⇧⌘S`.
    shell.update(cx, |s, cx| {
        s.state_mut().focus_panel(inbox_pid);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("cmd-shift-a");
    cx.simulate_frame();
    let picker_chat_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    cx.simulate_keystrokes("cmd-p i n");
    cx.simulate_frame();
    cx.simulate_keystrokes("cmd-shift-s");
    cx.simulate_frame();
    cx.simulate_keystrokes("b");
    cx.simulate_frame();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.state().focused_panel_id(), Some(picker_chat_pid));
        assert!(s.state().is_focus_in_sidebar());
        match &s.state().panels[&picker_chat_pid].state {
            PanelState::AgentConversation {
                picker_open,
                picker_query,
                ..
            } => {
                assert!(*picker_open);
                assert_eq!(picker_query, "inb");
            }
            other => panic!("expected AgentConversation, got {other:?}"),
        }
    });

    // 4. Form TextLine (`subject` on a MailDraft child in non-empty Main):
    //    type "ab", move caret left 1 ("a|b"), `⇧⌘S` -> focus & caret stay in `subject`, typing "z" -> "azb".
    let draft_pid = shell.update(cx, |s, cx| {
        s.state_mut().focus_panel(inbox_pid);
        s.state_mut().open_child_from(
            inbox_pid,
            superapp_core::NavTarget::new("mail.draft", "new", "Draft"),
            false,
        );
        let pid = s.state().focused_panel_id().unwrap();
        s.state_mut().set_panel_form_field(pid, "subject", String::new());
        s.focus_form_field_for_test(pid, "subject");
        s.notify_state_changed_now(cx);
        pid
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("a b left");
    cx.simulate_frame();
    cx.simulate_keystrokes("cmd-shift-s");
    cx.simulate_frame();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.state().focused_panel_id(), Some(draft_pid));
        assert!(s.state().is_focus_in_sidebar());
        assert_eq!(s.active_form_field(), Some((draft_pid, "subject")));
        assert_eq!(s.state().current_locus().main.panels, vec![inbox_pid]);
    });
    cx.simulate_keystrokes("z");
    cx.simulate_frame();
    let subject = shell.read_with(cx, |s, _| match &s.state().panels[&draft_pid].state {
        PanelState::MailDraft { draft, .. } => draft.subject.clone(),
        other => panic!("expected MailDraft, got {other:?}"),
    });
    assert_eq!(subject, "azb");

    // 5. ListView filter (`SqlQuery` child in Locus 2 `[SqlTables, SqlQuery, SqlRow]`):
    //    press `/`, type "ab", move caret left 1 ("a|b"), `⇧⌘S` -> focus & caret stay in filter,
    //    typing "z" -> "azb"; repeating `⇧⌘S` while already in Sidebar also keeps focus & caret ("azqb").
    cx.simulate_keystrokes("cmd-2");
    cx.simulate_frame();
    let (tables_pid, query_pid) = shell.read_with(cx, |s, _| {
        let l = s.state().current_locus();
        (l.main.panels[0], s.state().focused_panel_id().unwrap())
    });
    assert_ne!(tables_pid, query_pid);
    cx.simulate_keystrokes("/ a b left");
    cx.simulate_frame();
    assert!(shell.read_with(cx, |s, _| s.state().is_focused_filter_active()));
    cx.simulate_keystrokes("cmd-shift-s");
    cx.simulate_frame();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.state().focused_panel_id(), Some(query_pid));
        assert!(s.state().is_focus_in_sidebar());
        assert!(s.state().is_focused_filter_active());
        assert_eq!(s.state().current_locus().main.panels, vec![tables_pid]);
    });
    cx.simulate_keystrokes("z");
    cx.simulate_frame();
    let filter_after = shell.read_with(cx, |s, _| {
        s.state().panels[&query_pid]
            .list_state()
            .unwrap()
            .filter_text
            .clone()
    });
    assert_eq!(filter_after, "azb");

    // Re-triggering `⇧⌘S` while already root of Sidebar (no-op) preserves filter focus & caret too.
    cx.simulate_keystrokes("cmd-shift-s q");
    cx.simulate_frame();
    let filter_after_noop = shell.read_with(cx, |s, _| {
        assert_eq!(s.state().focused_panel_id(), Some(query_pid));
        assert!(s.state().is_focus_in_sidebar());
        assert!(s.state().is_focused_filter_active());
        s.state().panels[&query_pid]
            .list_state()
            .unwrap()
            .filter_text
            .clone()
    });
    assert_eq!(filter_after_noop, "azqb");

    // 6. Moving an unfocused panel into an already-focused Sidebar keeps the focused Sidebar
    //    panel and its active filter/caret untouched.
    shell.update(cx, |s, cx| {
        assert!(s.state_mut().move_panel_to_current_sidebar(tables_pid));
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("w");
    cx.simulate_frame();
    let filter_after_bg_move = shell.read_with(cx, |s, _| {
        assert_eq!(s.state().focused_panel_id(), Some(query_pid));
        assert!(s.state().is_focus_in_sidebar());
        assert!(s.state().is_focused_filter_active());
        s.state().panels[&query_pid]
            .list_state()
            .unwrap()
            .filter_text
            .clone()
    });
    assert_eq!(filter_after_bg_move, "azqwb");

    // 7. Fullscreen (`⇧⌘F`) panel with active text input -> `⇧⌘S` exits Fullscreen, keeps panel
    //    focused in Sidebar, and preserves exact composer caret.
    cx.simulate_keystrokes("cmd-1");
    cx.simulate_frame();
    shell.update(cx, |s, cx| {
        s.state_mut().focus_panel(inbox_pid);
        s.notify_state_changed_now(cx);
    });
    cx.simulate_frame();
    cx.simulate_keystrokes("cmd-shift-a");
    cx.simulate_frame();
    let fs_chat_pid = shell.read_with(cx, |s, _| s.state().focused_panel_id().unwrap());
    cx.simulate_keystrokes("cmd-shift-f");
    cx.simulate_frame();
    assert!(shell.read_with(cx, |s, _| s.state().is_fullscreen()));
    cx.simulate_keystrokes("f s left");
    cx.simulate_frame();
    cx.simulate_keystrokes("cmd-shift-s");
    cx.simulate_frame();
    shell.read_with(cx, |s, _| {
        assert!(!s.state().is_fullscreen());
        assert_eq!(s.state().focused_panel_id(), Some(fs_chat_pid));
        assert!(s.state().is_focus_in_sidebar());
        assert_eq!(s.editing_panel(), Some(fs_chat_pid));
    });
    cx.simulate_keystrokes("!");
    cx.simulate_frame();
    let fs_chat_text = shell.read_with(cx, |s, _| {
        s.state().panels[&fs_chat_pid]
            .editor_text()
            .unwrap()
            .to_string()
    });
    assert_eq!(fs_chat_text, "f!s");
}

#[gpui::test]
fn multiline_list_row_preview_never_overflows_or_clips_title(cx: &mut TestAppContext) {
    use superapp_core::{AgentChatSummary, AgentHydration, AgentRunStatus, DEFAULT_AGENT_MODEL};

    let mut state = ShellState::demo();
    state.apply_agent_hydration(AgentHydration {
        chats: vec![
            AgentChatSummary {
                id: "1".into(),
                title: "Single-line chat".into(),
                model: DEFAULT_AGENT_MODEL.into(),
                status: AgentRunStatus::Done,
                last_preview: "The Inbox Dashboard is now open as a child panel beside the chat.".into(),
                updated_ms: 2_000,
                updated_label: "20:12".into(),
                turn_count: 2,
                awaiting_approval: false,
                last_error: None,
                active_origin_label: None,
                sync_excluded: false,
                panel_origin_slug: None,
                panel_origin_id: None,
            },
            AgentChatSummary {
                id: "2".into(),
                title: "Translate DHL email".into(),
                model: DEFAULT_AGENT_MODEL.into(),
                status: AgentRunStatus::Done,
                // Short first line followed by blank lines & horizontal rule (exact repro of
                // GPUI `.truncate()` splitting on hard `\n` and shifting title off the top edge).
                last_preview: "Here's the DHL email in English:\n\n---\n\n**Subject:** Your parcel arrives tomorrow\n\nTracking: 12345".into(),
                updated_ms: 1_900,
                updated_label: "19:40".into(),
                turn_count: 2,
                awaiting_approval: false,
                last_error: None,
                active_origin_label: None,
                sync_excluded: false,
                panel_origin_slug: None,
                panel_origin_id: None,
            },
        ],
        chat_details: Vec::new(),
        api_key_configured: true,
        api_key_source: "test".into(),
        default_model: DEFAULT_AGENT_MODEL.into(),
        settings_status: None,
        local_device_id: String::new(),
        panel_approvals: Vec::new(),
    });
    state.launch_into_new_locus(PanelKey::new("agent.sessions", "all"));
    let agents_pid = state.focused_panel_id().expect("agent.sessions panel focused");
    let (_shell, cx, probe) = mount_shell(cx, state);
    cx.simulate_frame();

    let snap = probe.snapshot();
    let rows = snap
        .list_rows
        .get(&agents_pid)
        .expect("agent.sessions list rows must be probed");
    assert_eq!(rows.len(), 2);

    let r1 = rows.iter().find(|r| r.key == "chat:1").unwrap();
    let r2 = rows.iter().find(|r| r.key == "chat:2").unwrap();
    let c1 = snap
        .list_row_content_bounds
        .get(&(agents_pid, "chat:1".into()))
        .expect("chat:1 content bounds must be probed");
    let c2 = snap
        .list_row_content_bounds
        .get(&(agents_pid, "chat:2".into()))
        .expect("chat:2 content bounds must be probed");

    let r2_top: f32 = r2.bounds.origin.y.into();
    let r2_h: f32 = r2.bounds.size.height.into();
    let c1_h: f32 = c1.size.height.into();
    let c2_top: f32 = c2.origin.y.into();
    let c2_h: f32 = c2.size.height.into();
    let r1_h: f32 = r1.bounds.size.height.into();

    assert!(
        c2_top >= r2_top - 0.5,
        "multiline subtitle pushed row content above top edge (content_y={c2_top}, row_y={r2_top})"
    );
    assert!(
        c2_h <= r2_h + 0.5,
        "multiline subtitle expanded content taller than row slot (content_h={c2_h}, row_h={r2_h})"
    );
    assert!(
        (c2_h - c1_h).abs() < 1.0 && (r2_h - r1_h).abs() < 1.0,
        "multiline row height must match single-line row (c1={c1_h}, c2={c2_h}, r1={r1_h}, r2={r2_h})"
    );
}
