//! In-memory seeded prototype store and domain records for Superapp v2.

use crate::mail_model::MailHydration;
use crate::ui::FeedEntry;

#[derive(Clone, Debug)]
pub struct MailMessage {
    pub id: String,
    pub sender: String,
    pub role: String,
    pub timestamp: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct MailThreadData {
    pub id: String,
    pub subject: String,
    pub from_name: String,
    pub from_email: String,
    pub from_contact_id: String,
    pub time: String,
    pub tag: Option<String>,
    pub unread: bool,
    pub starred: bool,
    pub archived: bool,
    pub messages: Vec<MailMessage>,
}

#[derive(Clone, Debug)]
pub struct FileEntryData {
    pub path: String,
    pub parent_dir: String,
    pub name: String,
    pub is_dir: bool,
    pub ext: Option<String>,
    pub size: String,
    pub modified: String,
    pub modified_recently: bool,
    pub summary: String,
    pub preview_content: String,
    pub deleted: bool,
}

#[derive(Clone, Debug)]
pub struct ContactData {
    pub id: String,
    pub name: String,
    pub role: String,
    pub email: String,
    pub location: String,
    pub notes: String,
    pub primary_thread_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct NoteMeta {
    pub id: String,
    pub title: String,
    pub updated: String,
    pub tags: Vec<String>,
    pub initial_body: String,
    pub backlinks: Vec<(String, String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskEntry {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub checked: bool,
    pub area: String,
}

#[derive(Clone, Debug)]
pub struct MilestoneData {
    pub id: String,
    pub title: String,
    pub phase: String,
    pub owner: String,
    pub summary: String,
    pub initial_tasks: Vec<TaskEntry>,
}

#[derive(Clone, Debug)]
pub struct SqlTableData {
    pub name: String,
    pub row_count: usize,
    pub size_label: String,
    pub description: String,
    pub schema_sql: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct AgentSessionData {
    pub id: String,
    pub title: String,
    pub model: String,
    pub status: String,
    pub summary: String,
    pub attached_context: String,
    pub turns: Vec<FeedEntry>,
}

#[derive(Clone, Debug)]
pub struct DemoStore {
    pub threads: Vec<MailThreadData>,
    pub mail: MailHydration,
    pub mail_live_mode: bool,
    pub mail_fts_matches: Option<Vec<String>>,
    pub files: Vec<FileEntryData>,
    pub contacts: Vec<ContactData>,
    pub notes: Vec<NoteMeta>,
    pub milestones: Vec<MilestoneData>,
    pub sql_tables: Vec<SqlTableData>,
    pub agent_sessions: Vec<AgentSessionData>,
}

impl Default for DemoStore {
    fn default() -> Self {
        Self::seeded()
    }
}

impl DemoStore {
    pub fn seeded() -> Self {
        let threads = vec![
            MailThreadData {
                id: "thr-101".into(),
                subject: "v2 UI Language & Windows Phone typography".into(),
                from_name: "Elena Rostova".into(),
                from_email: "elena@atelier.studio".into(),
                from_contact_id: "ct-elena".into(),
                time: "16:42".into(),
                tag: Some("Design".into()),
                unread: true,
                starred: true,
                archived: false,
                messages: vec![
                    MailMessage {
                        id: "m1".into(),
                        sender: "Elena Rostova".into(),
                        role: "Design Partner".into(),
                        timestamp: "Today, 15:18".into(),
                        body: "Removing actions from inside panels into a shared footer transforms the silhouette. Panels stop feeling like browser windows and start reading like architectural pages.\n\nKeep display headings oversized and light—let type carry hierarchy instead of heavy chrome.".into(),
                    },
                    MailMessage {
                        id: "m2".into(),
                        sender: "You".into(),
                        role: "Author".into(),
                        timestamp: "Today, 16:05".into(),
                        body: "Agreed. And keeping the palette strictly monochrome—reserving color strictly for real signals and destructive actions—makes everything immediately calmer.".into(),
                    },
                    MailMessage {
                        id: "m3".into(),
                        sender: "Elena Rostova".into(),
                        role: "Design Partner".into(),
                        timestamp: "Today, 16:42".into(),
                        body: "And inside the right 1/3 sidebar, children should open right inside the sidebar itself with quiet left/right indicators and a hierarchy switcher.".into(),
                    },
                ],
            },
            MailThreadData {
                id: "thr-102".into(),
                subject: "GPUI 0.2.2 Metal rendering & selectable prose".into(),
                from_name: "Marcus Chen".into(),
                from_email: "mchen@systems.dev".into(),
                from_contact_id: "ct-marcus".into(),
                time: "14:15".into(),
                tag: Some("Engine".into()),
                unread: true,
                starred: false,
                archived: false,
                messages: vec![MailMessage {
                    id: "m4".into(),
                    sender: "Marcus Chen".into(),
                    role: "Systems Engineer".into(),
                    timestamp: "Today, 14:15".into(),
                    body: "GPUI's TextLayout exposes exact byte-index hit testing across wrapped lines via index_for_position(). Pairing that with StyledText highlights gives native multi-line text selection everywhere by default.".into(),
                }],
            },
            MailThreadData {
                id: "thr-103".into(),
                subject: "Linear Locus hierarchies vs freeform grids".into(),
                from_name: "Soren Lindqvist".into(),
                from_email: "soren@nordic.io".into(),
                from_contact_id: "ct-soren".into(),
                time: "11:08".into(),
                tag: Some("Architecture".into()),
                unread: false,
                starred: true,
                archived: false,
                messages: vec![MailMessage {
                    id: "m5".into(),
                    sender: "Soren Lindqvist".into(),
                    role: "Advisor".into(),
                    timestamp: "Today, 11:08".into(),
                    body: "Enforcing at most one parent and one child per panel removes 80% of spatial bookkeeping. Any panel detaches with its child chain into the Locus sidebar or a brand-new Locus.".into(),
                }],
            },
            MailThreadData {
                id: "thr-104".into(),
                subject: "SQLite provenance queries for Panel Context".into(),
                from_name: "Nadia Okafor".into(),
                from_email: "nadia@localfirst.org".into(),
                from_contact_id: "ct-nadia".into(),
                time: "Yesterday".into(),
                tag: Some("Data".into()),
                unread: false,
                starred: false,
                archived: false,
                messages: vec![MailMessage {
                    id: "m6".into(),
                    sender: "Nadia Okafor".into(),
                    role: "Database Lead".into(),
                    timestamp: "Yesterday, 19:30".into(),
                    body: "Every panel declares the SQL queries populating its rows. Cmd+I copies identity, parent/child graph, SQL queries, and available actions as Markdown.".into(),
                }],
            },
            MailThreadData {
                id: "thr-105".into(),
                subject: "Zoom-out overview ergonomics on desktop & touch".into(),
                from_name: "Hanna Berg".into(),
                from_email: "hanna@mobilecraft.co".into(),
                from_contact_id: "ct-hanna".into(),
                time: "Mon".into(),
                tag: Some("Design".into()),
                unread: true,
                starred: false,
                archived: false,
                messages: vec![MailMessage {
                    id: "m7".into(),
                    sender: "Hanna Berg".into(),
                    role: "Mobile UX".into(),
                    timestamp: "Monday, 09:20".into(),
                    body: "Smooth camera zoom-out keeps spatial continuity instead of breaking context with a modal popup. Dragging a panel carries its child chain cleanly onto any Locus stage or sidebar.".into(),
                }],
            },
        ];

        let files = vec![
            FileEntryData {
                path: "/superapp/crates".into(),
                parent_dir: "/superapp".into(),
                name: "crates/".into(),
                is_dir: true,
                ext: None,
                size: "3 files".into(),
                modified: "17:15".into(),
                modified_recently: true,
                summary: "Core kernel and GPUI desktop crates".into(),
                preview_content: String::new(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/docs".into(),
                parent_dir: "/superapp".into(),
                name: "docs/".into(),
                is_dir: true,
                ext: None,
                size: "1 file".into(),
                modified: "17:09".into(),
                modified_recently: true,
                summary: "v2 design specification".into(),
                preview_content: String::new(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/Cargo.toml".into(),
                parent_dir: "/superapp".into(),
                name: "Cargo.toml".into(),
                is_dir: false,
                ext: Some("toml".into()),
                size: "218 B".into(),
                modified: "17:11".into(),
                modified_recently: true,
                summary: "Workspace manifest".into(),
                preview_content: "[workspace]\nresolver = \"2\"\nmembers = [\"crates/core\", \"crates/desktop\", \"crates/android-jni\"]\n".into(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/README.md".into(),
                parent_dir: "/superapp".into(),
                name: "README.md".into(),
                is_dir: false,
                ext: Some("md".into()),
                size: "1.6 KB".into(),
                modified: "17:10".into(),
                modified_recently: false,
                summary: "Superapp v2 overview and commands".into(),
                preview_content: "# superapp v2\n\nUniversal UI language over GPUI & Fold 8 Compose.\n".into(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/crates/listview.rs".into(),
                parent_dir: "/superapp/crates".into(),
                name: "listview.rs".into(),
                is_dir: false,
                ext: Some("rs".into()),
                size: "14.8 KB".into(),
                modified: "Just now".into(),
                modified_recently: true,
                summary: "Reusable ListView search, @tags, marks, and preview".into(),
                preview_content: "pub struct ListState {\n    pub filter_text: String,\n    pub cursor_key: Option<String>,\n    pub marks: BTreeSet<String>,\n}\n".into(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/crates/layout.rs".into(),
                parent_dir: "/superapp/crates".into(),
                name: "layout.rs".into(),
                is_dir: false,
                ext: Some("rs".into()),
                size: "5.2 KB".into(),
                modified: "17:16".into(),
                modified_recently: true,
                summary: "12-unit responsive width math & horizontal camera".into(),
                preview_content: "pub fn compute_stage_layout(...) -> StageLayout".into(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/crates/effects.rs".into(),
                parent_dir: "/superapp/crates".into(),
                name: "effects.rs".into(),
                is_dir: false,
                ext: Some("rs".into()),
                size: "1.9 KB".into(),
                modified: "Just now".into(),
                modified_recently: true,
                summary: "Isolated Effect enum and deterministic FakeClock".into(),
                preview_content: "pub enum Effect {\n    CopyToClipboard { label: String, text: String },\n    SendMail { to: String, subject: String, body: String },\n    SaveNote { note_id: String, title: String, bytes: usize },\n}\n".into(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/docs/DESIGN.md".into(),
                parent_dir: "/superapp/docs".into(),
                name: "DESIGN.md".into(),
                is_dir: false,
                ext: Some("md".into()),
                size: "7.2 KB".into(),
                modified: "Just now".into(),
                modified_recently: true,
                summary: "Superapp v2 design specification".into(),
                preview_content: "# Superapp v2 — Design Specification\n\nComposable semantic bricks, true monochrome, live sidebar hierarchies, zoom-out overview.\n".into(),
                deleted: false,
            },
        ];

        let contacts = vec![
            ContactData {
                id: "ct-elena".into(),
                name: "Elena Rostova".into(),
                role: "Design Partner · Atelier Studio".into(),
                email: "elena@atelier.studio".into(),
                location: "Zurich".into(),
                notes: "Typographic hierarchy, true monochrome discipline, desktop/mobile spatial continuity.".into(),
                primary_thread_id: Some("thr-101".into()),
            },
            ContactData {
                id: "ct-marcus".into(),
                name: "Marcus Chen".into(),
                role: "Systems Engineer · GPU & Layout".into(),
                email: "mchen@systems.dev".into(),
                location: "Seattle".into(),
                notes: "GPUI text shaping, layout invariants, and headless verification.".into(),
                primary_thread_id: Some("thr-102".into()),
            },
            ContactData {
                id: "ct-soren".into(),
                name: "Soren Lindqvist".into(),
                role: "Product Architecture Advisor".into(),
                email: "soren@nordic.io".into(),
                location: "Stockholm".into(),
                notes: "Strict linear chains, sidebar navigation, keyboard-first ergonomics.".into(),
                primary_thread_id: Some("thr-103".into()),
            },
            ContactData {
                id: "ct-nadia".into(),
                name: "Nadia Okafor".into(),
                role: "Database & Sync Lead".into(),
                email: "nadia@localfirst.org".into(),
                location: "London".into(),
                notes: "Reactive SQLite queries and Panel Context provenance.".into(),
                primary_thread_id: Some("thr-104".into()),
            },
            ContactData {
                id: "ct-hanna".into(),
                name: "Hanna Berg".into(),
                role: "Mobile Interaction Designer".into(),
                email: "hanna@mobilecraft.co".into(),
                location: "Berlin".into(),
                notes: "Zoom-out overview drag-and-drop and touch parity.".into(),
                primary_thread_id: Some("thr-105".into()),
            },
        ];

        let notes = vec![
            NoteMeta {
                id: "note-manifesto".into(),
                title: "Superapp v2 Manifesto".into(),
                updated: "4m ago".into(),
                tags: vec!["core".into(), "ui-language".into(), "spec".into()],
                initial_body: "1. Composable semantic UI bricks power every app cleanly.\n\n2. One reusable ListView handles search, @tags, marks, checklists, tables, and live preview.\n\n3. Main stage is horizontally scrollable; right 1/3 sidebar opens children in place with left/right indicators and a hierarchy switcher.\n\n4. True monochrome palette with surgical accents reserved strictly for real signals.\n\n5. Local panel undo only (Cmd+Z); workspace movement belongs to Navigational History.".into(),
                backlinks: vec![
                    ("v2 UI Language & Windows Phone typography".into(), "mail.thread".into(), "thr-101".into()),
                    ("Phase 1: GPUI Desktop Prototype".into(), "tasks.milestone".into(), "ms-proto".into()),
                    ("Layout Engine Audit".into(), "agent.session".into(), "ag-layout".into()),
                ],
            },
            NoteMeta {
                id: "note-typography".into(),
                title: "Typography as Chrome".into(),
                updated: "2h ago".into(),
                tags: vec!["visual".into(), "metro".into()],
                initial_body: "No redundant panel headers, no checkbox clutter, no rainbow badges.\n\n- Light display titles anchor each panel directly.\n- Neutral monochrome surfaces separate depth quietly.\n- Every word is selectable by default.".into(),
                backlinks: vec![(
                    "v2 UI Language & Windows Phone typography".into(),
                    "mail.thread".into(),
                    "thr-101".into(),
                )],
            },
            NoteMeta {
                id: "note-testability".into(),
                title: "Headless & Isolated Effects".into(),
                updated: "Just now".into(),
                tags: vec!["testing".into(), "core".into()],
                initial_body: "Every mutation emits structured Effect values into an inspectable EffectLog. HeadlessSession scripts exercise full keyboard, filter, mark/deselect, sidebar navigation, horizontal scroll, overview DnD, and layout invariants without a window.".into(),
                backlinks: vec![(
                    "Layout Engine Audit".into(),
                    "agent.session".into(),
                    "ag-layout".into(),
                )],
            },
        ];

        let milestones = vec![
            MilestoneData {
                id: "ms-proto".into(),
                title: "Phase 1: GPUI Desktop Prototype".into(),
                phase: "Active".into(),
                owner: "Shell".into(),
                summary: "Borderless fullscreen, true monochrome, live sidebar navigation, zoom-out overview, reusable ListView, headless testability.".into(),
                initial_tasks: vec![
                    TaskEntry {
                        id: "t1".into(),
                        label: "Borderless non-native fullscreen & custom icon".into(),
                        detail: "Visible display frame, zero OS window decorations".into(),
                        checked: true,
                        area: "macOS".into(),
                    },
                    TaskEntry {
                        id: "t2".into(),
                        label: "True monochrome theme with surgical accents".into(),
                        detail: "Drop dark mode; reserve color strictly for alerts & unread signal".into(),
                        checked: true,
                        area: "Visual".into(),
                    },
                    TaskEntry {
                        id: "t3".into(),
                        label: "Live in-place Sidebar with left/right & hierarchy switcher".into(),
                        detail: "Children open in the same right 1/3 sidebar".into(),
                        checked: true,
                        area: "Sidebar".into(),
                    },
                    TaskEntry {
                        id: "t4".into(),
                        label: "Smooth zoom-out Overview with direct drag-and-drop".into(),
                        detail: "Spring camera zoom instead of modal overlay".into(),
                        checked: true,
                        area: "Overview".into(),
                    },
                    TaskEntry {
                        id: "t5".into(),
                        label: "Isolated Effects + Headless E2E verification harness".into(),
                        detail: "Deterministic tests & `--headless` CLI suite".into(),
                        checked: true,
                        area: "Testing".into(),
                    },
                    TaskEntry {
                        id: "t6".into(),
                        label: "Android touch renderer over same core IR".into(),
                        detail: "Galaxy Fold 8 Cover + Inner parity".into(),
                        checked: true,
                        area: "Mobile".into(),
                    },
                ],
            },
            MilestoneData {
                id: "ms-lang".into(),
                title: "Universal Semantic UI Language".into(),
                phase: "Review".into(),
                owner: "Spec".into(),
                summary: "Header, ListView, Meta, Text, Feed, Editor — extensible semantic bricks, zero bespoke app chrome.".into(),
                initial_tasks: vec![
                    TaskEntry {
                        id: "l1".into(),
                        label: "Unify Lists, Tables, and Checklists into ListView".into(),
                        detail: "One filter/mark/preview engine reused everywhere".into(),
                        checked: true,
                        area: "Bricks".into(),
                    },
                    TaskEntry {
                        id: "l2".into(),
                        label: "Unify Prose, Quotes, Code, and Callouts into Text".into(),
                        detail: "All selectable by default".into(),
                        checked: true,
                        area: "Bricks".into(),
                    },
                ],
            },
        ];

        let sql_tables = vec![
            SqlTableData {
                name: "mail_threads".into(),
                row_count: 5,
                size_label: "42 KB".into(),
                description: "Normalized email threads synced across local devices.".into(),
                schema_sql: "CREATE TABLE mail_threads (\n  id TEXT PRIMARY KEY,\n  subject TEXT NOT NULL,\n  sender_id TEXT NOT NULL,\n  unread INTEGER NOT NULL,\n  starred INTEGER NOT NULL,\n  updated_at TEXT NOT NULL\n);".into(),
                columns: vec!["id".into(), "sender".into(), "subject".into(), "status".into(), "time".into()],
                rows: vec![
                    vec!["thr-101".into(), "Elena Rostova".into(), "v2 UI Language & Windows Phone typography".into(), "unread · ★".into(), "16:42".into()],
                    vec!["thr-102".into(), "Marcus Chen".into(), "GPUI 0.2.2 Metal rendering & selectable prose".into(), "unread".into(), "14:15".into()],
                    vec!["thr-103".into(), "Soren Lindqvist".into(), "Linear Locus hierarchies vs freeform grids".into(), "read · ★".into(), "11:08".into()],
                    vec!["thr-104".into(), "Nadia Okafor".into(), "SQLite provenance queries for Panel Context".into(), "read".into(), "Yesterday".into()],
                    vec!["thr-105".into(), "Hanna Berg".into(), "Zoom-out overview ergonomics on desktop & touch".into(), "unread".into(), "Mon".into()],
                ],
            },
            SqlTableData {
                name: "loci_state".into(),
                row_count: 3,
                size_label: "12 KB".into(),
                description: "Persistent Locus main chain and sidebar hierarchies.".into(),
                schema_sql: "CREATE TABLE loci_state (\n  locus_id INTEGER PRIMARY KEY,\n  sidebar_open INTEGER NOT NULL,\n  active_sidebar INTEGER NOT NULL\n);".into(),
                columns: vec!["locus".into(), "root".into(), "sidebar".into(), "focus".into(), "layout".into()],
                rows: vec![
                    vec!["#1".into(), "inbox".into(), "2 chains".into(), "main".into(), "5u + 6u".into()],
                    vec!["#2".into(), "notes".into(), "1 chain".into(), "main".into(), "4u + 7u + 4u".into()],
                    vec!["#3".into(), "superapp/".into(), "2 chains".into(), "main".into(), "5u + 5u".into()],
                ],
            },
            SqlTableData {
                name: "effects_log".into(),
                row_count: 6,
                size_label: "4 KB".into(),
                description: "Isolated side-effect stream emitted by pure core transitions.".into(),
                schema_sql: "CREATE TABLE effects_log (\n  seq INTEGER PRIMARY KEY,\n  kind TEXT NOT NULL,\n  payload TEXT NOT NULL\n);".into(),
                columns: vec!["seq".into(), "kind".into(), "target".into(), "mode".into(), "status".into()],
                rows: vec![
                    vec!["#01".into(), "CopyToClipboard".into(), "Panel Context Markdown".into(), "isolated".into(), "verified".into()],
                    vec!["#02".into(), "SaveNote".into(), "note-manifesto".into(), "isolated".into(), "verified".into()],
                    vec!["#03".into(), "ArchiveThreads".into(), "batch(2)".into(), "isolated".into(), "verified".into()],
                ],
            },
        ];

        let agent_sessions = vec![
            AgentSessionData {
                id: "ag-layout".into(),
                title: "Layout Engine Audit".into(),
                model: "Claude".into(),
                status: "Ready".into(),
                summary: "Verified 12-unit bounds, right 1/3 live sidebar, and non-snapping horizontal scroll.".into(),
                attached_context: "mail.inbox(primary) -> mail.thread(thr-101) [preview]".into(),
                turns: vec![
                    FeedEntry::plain(
                        "at1",
                        "You",
                        Some("Context: mail.inbox(primary)".into()),
                        "16:20",
                        "Verify that manual horizontal scrolling pans freely across a 3-panel chain while focus hops restore full focus + preview visibility.",
                        false,
                    ),
                    FeedEntry::plain(
                        "at2",
                        "Shell Auditor",
                        Some("Headless verifier".into()),
                        "16:21",
                        "Confirmed: manual scroll passes ensure_focus_visible=false and persists camera_x across frames; navigation commands pass ensure_focus_visible=true and keep focused + preview 100% on screen.",
                        true,
                    ),
                ],
            },
            AgentSessionData {
                id: "ag-triage".into(),
                title: "Inbox Briefing".into(),
                model: "Gemini".into(),
                status: "Idle".into(),
                summary: "Synthesizes unread threads into a compact digest.".into(),
                attached_context: "mail.thread(thr-101), mail.thread(thr-102)".into(),
                turns: vec![FeedEntry::plain(
                    "at3",
                    "Assistant",
                    Some("3 unread scanned".into()),
                    "16:45",
                    "Key items:\n1. True monochrome palette with zero redundant chrome.\n2. Live in-place sidebar navigation with left/right indicators.\n3. Smooth zoom-out overview replacing modal dialogs.",
                    true,
                )],
            },
        ];

        Self {
            threads,
            mail: MailHydration::default(),
            mail_live_mode: false,
            mail_fts_matches: None,
            files,
            contacts,
            notes,
            milestones,
            sql_tables,
            agent_sessions,
        }
    }
}
