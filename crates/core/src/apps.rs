//! Prototype applications built strictly from the 6 minimal Universal UI bricks.
//!
//! Every collection (Mail, Files, Contacts, Notes, Backlinks, Roadmap, Milestones,
//! SQL Tables, SQL Query Results, Agents) reuses the single universal `ListView`.
//! All side effects are returned as pure `Effect` values for isolated testability.

use crate::effects::{Effect, EffectLog, EffectStatus};
use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{LocalUndoStack, PanelAction, PanelId, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{
    Brick, FeedEntry, InlineStat, MetaEntry, NavTarget, TextKind, TextRunBlock, Tone, UiDocument,
};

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
                preview_content: "[workspace]\nresolver = \"2\"\nmembers = [\"crates/core\", \"crates/desktop\"]\n".into(),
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
                preview_content: "# superapp v2\n\nUniversal UI language over GPUI.\n".into(),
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
                preview_content: "# Superapp v2 — Design Specification\n\nSix composable bricks, true monochrome, live sidebar hierarchies, zoom-out overview.\n".into(),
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
                initial_body: "1. Six composable UI bricks power every app cleanly.\n\n2. One reusable ListView handles search, @tags, marks, checklists, tables, and live preview.\n\n3. Main stage is horizontally scrollable; right 1/3 sidebar opens children in place with left/right indicators and a hierarchy switcher.\n\n4. True monochrome palette with surgical accents reserved strictly for real signals.\n\n5. Local panel undo only (Cmd+Z); workspace movement belongs to Navigational History.".into(),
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
                        detail: "Phase 2 target".into(),
                        checked: false,
                        area: "Mobile".into(),
                    },
                ],
            },
            MilestoneData {
                id: "ms-lang".into(),
                title: "Six-Brick Universal UI Language".into(),
                phase: "Review".into(),
                owner: "Spec".into(),
                summary: "Header, ListView, Meta, Text, Feed, Editor — zero bespoke app chrome.".into(),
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
                    FeedEntry {
                        id: "at1".into(),
                        author: "You".into(),
                        role: Some("Context: mail.inbox(primary)".into()),
                        timestamp: "16:20".into(),
                        body: "Verify that manual horizontal scrolling pans freely across a 3-panel chain while focus hops restore full focus + preview visibility.".into(),
                        emphasized: false,
                    },
                    FeedEntry {
                        id: "at2".into(),
                        author: "Shell Auditor".into(),
                        role: Some("Headless verifier".into()),
                        timestamp: "16:21".into(),
                        body: "Confirmed: manual scroll passes ensure_focus_visible=false and persists camera_x across frames; navigation commands pass ensure_focus_visible=true and keep focused + preview 100% on screen.".into(),
                        emphasized: true,
                    },
                ],
            },
            AgentSessionData {
                id: "ag-triage".into(),
                title: "Inbox Briefing".into(),
                model: "Gemini".into(),
                status: "Idle".into(),
                summary: "Synthesizes unread threads into a compact digest.".into(),
                attached_context: "mail.thread(thr-101), mail.thread(thr-102)".into(),
                turns: vec![FeedEntry {
                    id: "at3".into(),
                    author: "Assistant".into(),
                    role: Some("3 unread scanned".into()),
                    timestamp: "16:45".into(),
                    body: "Key items:\n1. True monochrome palette with zero redundant chrome.\n2. Live in-place sidebar navigation with left/right indicators.\n3. Smooth zoom-out overview replacing modal dialogs.".into(),
                    emphasized: true,
                }],
            },
        ];

        Self {
            threads,
            files,
            contacts,
            notes,
            milestones,
            sql_tables,
            agent_sessions,
        }
    }
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LaunchTemplate {
    pub key: PanelKey,
    pub title: String,
    pub kind_label: String,
    pub subtitle: String,
    pub default_width: PanelWidth,
}

pub fn launch_catalog(store: &DemoStore) -> Vec<LaunchTemplate> {
    let mut items = vec![
        LaunchTemplate {
            key: PanelKey::new("mail.inbox", "primary"),
            title: "Inbox".into(),
            kind_label: "Mail".into(),
            subtitle: "Mail stream · @unread @starred @from: @tag:".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("files.dir", "/superapp"),
            title: "Files (/superapp)".into(),
            kind_label: "Files".into(),
            subtitle: "Directory browser · @dir @ext: @recent".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("contacts.list", "all"),
            title: "Contacts".into(),
            kind_label: "People".into(),
            subtitle: "Directory · @loc: @role:".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("notes.index", "all"),
            title: "Notes".into(),
            kind_label: "Notes".into(),
            subtitle: "Documents · @tag: @linked · local Cmd+Z undo".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("tasks.roadmap", "v2"),
            title: "Roadmap".into(),
            kind_label: "Tasks".into(),
            subtitle: "Milestones · @phase: @owner:".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("sql.tables", "local"),
            title: "SQL Explorer".into(),
            kind_label: "Data".into(),
            subtitle: "Local tables, queries, and row records".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("agent.sessions", "all"),
            title: "Agents".into(),
            kind_label: "Agent".into(),
            subtitle: "Context-aware sessions · @status: @model:".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("mail.draft", "new"),
            title: "New Email Draft".into(),
            kind_label: "Compose".into(),
            subtitle: "Message composer with local undo".into(),
            default_width: PanelWidth::new(6),
        },
        LaunchTemplate {
            key: PanelKey::new("system.effects", "all"),
            title: "Effects".into(),
            kind_label: "System".into(),
            subtitle: "Isolated side-effect log · @mail @note @files @clipboard @failed".into(),
            default_width: PanelWidth::new(5),
        },
    ];

    for t in &store.threads {
        if !t.archived {
            items.push(LaunchTemplate {
                key: PanelKey::new("mail.thread", &t.id),
                title: t.subject.clone(),
                kind_label: "Thread".into(),
                subtitle: format!("{} · {}", t.from_name, t.time),
                default_width: PanelWidth::new(6),
            });
        }
    }
    for n in &store.notes {
        items.push(LaunchTemplate {
            key: PanelKey::new("notes.doc", &n.id),
            title: n.title.clone(),
            kind_label: "Note".into(),
            subtitle: format!("{} · {}", n.updated, n.tags.join(", ")),
            default_width: PanelWidth::new(7),
        });
    }
    for m in &store.milestones {
        items.push(LaunchTemplate {
            key: PanelKey::new("tasks.milestone", &m.id),
            title: m.title.clone(),
            kind_label: "Milestone".into(),
            subtitle: format!("{} · {}", m.phase, m.owner),
            default_width: PanelWidth::new(6),
        });
    }
    for tbl in &store.sql_tables {
        items.push(LaunchTemplate {
            key: PanelKey::new("sql.query", &tbl.name),
            title: format!("SELECT * FROM {}", tbl.name),
            kind_label: "Query".into(),
            subtitle: tbl.description.clone(),
            default_width: PanelWidth::new(7),
        });
    }
    items
}

#[derive(Clone, Debug)]
pub enum PanelState {
    MailInbox { list: ListState },
    MailThread { thread_id: String },
    MailDraft {
        to: String,
        subject: String,
        body: LocalUndoStack<String>,
        sent: bool,
    },
    FilesDir { dir_path: String, list: ListState },
    FileCard { file_path: String },
    ContactsList { list: ListState },
    ContactCard { contact_id: String },
    NotesIndex { list: ListState },
    NoteEditor {
        note_id: String,
        title: String,
        body: LocalUndoStack<String>,
        saved_body: String,
    },
    NoteBacklinks { note_id: String, list: ListState },
    RoadmapIndex { list: ListState },
    MilestoneDetail {
        milestone_id: String,
        list: ListState,
        tasks: LocalUndoStack<Vec<TaskEntry>>,
    },
    SqlTables { list: ListState },
    SqlQueryView { table_name: String, list: ListState },
    SqlRowInspector { table_name: String, row_index: usize },
    AgentSessions { list: ListState },
    AgentConversation { session_id: String },
    EffectsLog { list: ListState },
    EffectDetail { effect_id: u64 },
}

#[derive(Clone, Debug)]
pub struct PanelInstance {
    pub id: PanelId,
    pub key: PanelKey,
    pub max_width: PanelWidth,
    pub state: PanelState,
}

#[derive(Clone, Debug)]
pub struct ActionOutcome {
    pub effect_action: ActionEffect,
    pub emitted: Vec<Effect>,
}

impl ActionOutcome {
    pub fn none() -> Self {
        Self {
            effect_action: ActionEffect::None,
            emitted: Vec::new(),
        }
    }

    pub fn notify(msg: impl Into<String>, tone: Tone) -> Self {
        Self {
            effect_action: ActionEffect::Notify(msg.into(), tone),
            emitted: Vec::new(),
        }
    }

    pub fn with_effect(mut self, effect: Effect) -> Self {
        self.emitted.push(effect);
        self
    }

    pub fn open_child(target: NavTarget, preview: bool) -> Self {
        Self {
            effect_action: ActionEffect::OpenChild { target, preview },
            emitted: Vec::new(),
        }
    }

    pub fn advance_preview(next_target: Option<NavTarget>) -> Self {
        Self {
            effect_action: ActionEffect::AdvancePreview(next_target),
            emitted: Vec::new(),
        }
    }

    pub fn item_removed(key: impl Into<String>) -> Self {
        Self {
            effect_action: ActionEffect::ItemRemoved { key: key.into() },
            emitted: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum ActionEffect {
    None,
    Notify(String, Tone),
    OpenChild { target: NavTarget, preview: bool },
    /// List panel archived/deleted row(s): advance any open child preview to `Option<NavTarget>`.
    AdvancePreview(Option<NavTarget>),
    /// Child panel archived/deleted its own item: advance parent list & preview/focused child in `last_move_dir`.
    ItemRemoved { key: String },
    CloseSelf,
    RetryEffect(u64),
    RetryAllFailedEffects,
    SimulateSyncError,
}

impl PanelInstance {
    pub fn from_key(id: PanelId, key: PanelKey, store: &DemoStore) -> Self {
        let (max_width, state) = match key.kind.as_str() {
            "mail.inbox" => (
                PanelWidth::new(5),
                PanelState::MailInbox {
                    list: ListState::new("inbox", "Filter (@unread @from: @starred)"),
                },
            ),
            "mail.thread" => (
                PanelWidth::new(6),
                PanelState::MailThread {
                    thread_id: key.arg.clone(),
                },
            ),
            "mail.draft" => {
                let (to, subject, body) = if let Some(t) = store.threads.iter().find(|t| t.id == key.arg) {
                    (
                        t.from_email.clone(),
                        format!("Re: {}", t.subject),
                        format!(
                            "Hi {},\n\nIterating on the v2 prototype now.\n",
                            t.from_name.split_whitespace().next().unwrap_or("there")
                        ),
                    )
                } else if key.arg.starts_with("group:") {
                    (
                        key.arg.trim_start_matches("group:").to_string(),
                        "Superapp v2 — Update".into(),
                        "Sharing the latest progress across the team.\n".into(),
                    )
                } else {
                    (
                        "elena@atelier.studio".into(),
                        "Superapp v2 — Review".into(),
                        "Notes on the six-brick UI language and live sidebar.\n".into(),
                    )
                };
                (
                    PanelWidth::new(6),
                    PanelState::MailDraft {
                        to,
                        subject,
                        body: LocalUndoStack::new(body),
                        sent: false,
                    },
                )
            }
            "files.dir" => {
                let dir_path = if key.arg.is_empty() {
                    "/superapp".into()
                } else {
                    key.arg.clone()
                };
                (
                    PanelWidth::new(5),
                    PanelState::FilesDir {
                        dir_path: dir_path.clone(),
                        list: ListState::new(format!("dir-{}", dir_path), "Filter (@dir @ext:rs @recent)"),
                    },
                )
            }
            "files.card" => (
                PanelWidth::new(6),
                PanelState::FileCard {
                    file_path: key.arg.clone(),
                },
            ),
            "contacts.list" => (
                PanelWidth::new(4),
                PanelState::ContactsList {
                    list: ListState::new("contacts", "Filter (@loc: @role:)"),
                },
            ),
            "contacts.card" => (
                PanelWidth::new(5),
                PanelState::ContactCard {
                    contact_id: key.arg.clone(),
                },
            ),
            "notes.index" => (
                PanelWidth::new(4),
                PanelState::NotesIndex {
                    list: ListState::new("notes", "Filter (@tag: @linked)"),
                },
            ),
            "notes.doc" => {
                let meta = store
                    .notes
                    .iter()
                    .find(|n| n.id == key.arg)
                    .or_else(|| store.notes.first());
                let (note_id, title, body) = match meta {
                    Some(m) => (m.id.clone(), m.title.clone(), m.initial_body.clone()),
                    None => (key.arg.clone(), "Untitled".into(), String::new()),
                };
                (
                    PanelWidth::new(7),
                    PanelState::NoteEditor {
                        note_id,
                        title,
                        saved_body: body.clone(),
                        body: LocalUndoStack::new(body),
                    },
                )
            }
            "notes.backlinks" => (
                PanelWidth::new(4),
                PanelState::NoteBacklinks {
                    note_id: key.arg.clone(),
                    list: ListState::new("backlinks", "Filter (@kind:)"),
                },
            ),
            "tasks.roadmap" => (
                PanelWidth::new(5),
                PanelState::RoadmapIndex {
                    list: ListState::new("roadmap", "Filter (@phase: @owner:)"),
                },
            ),
            "tasks.milestone" => {
                let ms = store
                    .milestones
                    .iter()
                    .find(|m| m.id == key.arg)
                    .or_else(|| store.milestones.first());
                let (milestone_id, tasks) = match ms {
                    Some(m) => (m.id.clone(), m.initial_tasks.clone()),
                    None => (key.arg.clone(), Vec::new()),
                };
                (
                    PanelWidth::new(6),
                    PanelState::MilestoneDetail {
                        milestone_id,
                        list: ListState::new("tasks", "Filter (@done @open @area:)"),
                        tasks: LocalUndoStack::new(tasks),
                    },
                )
            }
            "sql.tables" => (
                PanelWidth::new(4),
                PanelState::SqlTables {
                    list: ListState::new("sql-tables", "Filter tables"),
                },
            ),
            "sql.query" => {
                let cols = store
                    .sql_tables
                    .iter()
                    .find(|t| t.name == key.arg)
                    .map(|t| t.columns.clone())
                    .unwrap_or_default();
                (
                    PanelWidth::new(7),
                    PanelState::SqlQueryView {
                        table_name: key.arg.clone(),
                        list: ListState::new(format!("sql-{}", key.arg), "Filter rows").with_columns(cols),
                    },
                )
            }
            "sql.row" => {
                let mut parts = key.arg.splitn(2, ':');
                let table_name = parts.next().unwrap_or("mail_threads").to_string();
                let row_index = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                (
                    PanelWidth::new(5),
                    PanelState::SqlRowInspector {
                        table_name,
                        row_index,
                    },
                )
            }
            "agent.sessions" => (
                PanelWidth::new(4),
                PanelState::AgentSessions {
                    list: ListState::new("agents", "Filter (@status: @model:)"),
                },
            ),
            "agent.session" => (
                PanelWidth::new(7),
                PanelState::AgentConversation {
                    session_id: key.arg.clone(),
                },
            ),
            "system.effects" => (
                PanelWidth::new(5),
                PanelState::EffectsLog {
                    list: ListState::new("effects", "Filter (@mail @note @files @clipboard @failed)"),
                },
            ),
            "system.effect_detail" => (
                PanelWidth::new(6),
                PanelState::EffectDetail {
                    effect_id: key.arg.parse::<u64>().unwrap_or(1),
                },
            ),
            _ => (
                PanelWidth::new(5),
                PanelState::NoteEditor {
                    note_id: "custom".into(),
                    title: key.display(),
                    body: LocalUndoStack::new(String::new()),
                    saved_body: String::new(),
                },
            ),
        };

        Self {
            id,
            key,
            max_width,
            state,
        }
    }

    // -------------------------------------------------------------------------
    // Unified Reusable ListView Interface (EVERY collection shares this!)
    // -------------------------------------------------------------------------

    pub fn list_state(&self) -> Option<&ListState> {
        match &self.state {
            PanelState::MailInbox { list }
            | PanelState::FilesDir { list, .. }
            | PanelState::ContactsList { list }
            | PanelState::NotesIndex { list }
            | PanelState::NoteBacklinks { list, .. }
            | PanelState::RoadmapIndex { list }
            | PanelState::MilestoneDetail { list, .. }
            | PanelState::SqlTables { list }
            | PanelState::SqlQueryView { list, .. }
            | PanelState::AgentSessions { list }
            | PanelState::EffectsLog { list } => Some(list),
            _ => None,
        }
    }

    pub fn list_state_mut(&mut self) -> Option<&mut ListState> {
        match &mut self.state {
            PanelState::MailInbox { list }
            | PanelState::FilesDir { list, .. }
            | PanelState::ContactsList { list }
            | PanelState::NotesIndex { list }
            | PanelState::NoteBacklinks { list, .. }
            | PanelState::RoadmapIndex { list }
            | PanelState::MilestoneDetail { list, .. }
            | PanelState::SqlTables { list }
            | PanelState::SqlQueryView { list, .. }
            | PanelState::AgentSessions { list }
            | PanelState::EffectsLog { list } => Some(list),
            _ => None,
        }
    }

    pub fn list_source(
        &self,
        store: &DemoStore,
        effects: &EffectLog,
    ) -> Option<(Vec<ListRow>, Vec<FilterTagDef>)> {
        match &self.state {
            PanelState::MailInbox { .. } => {
                let rows = store
                    .threads
                    .iter()
                    .filter(|t| !t.archived)
                    .map(|t| {
                        let snippet = t.messages.last().map(|m| m.body.as_str()).unwrap_or("");
                        let mut row = ListRow::new(&t.id, &t.subject)
                            .subtitle(format!("{} — {}", t.from_name, snippet))
                            .meta(&t.time)
                            .unread(t.unread)
                            .starred(t.starred)
                            .target(NavTarget::new("mail.thread", &t.id, &t.subject))
                            .search_blob(format!("{} {} {}", t.from_email, t.from_name, snippet))
                            .with_bool_tag("unread", t.unread)
                            .with_bool_tag("starred", t.starred)
                            .with_field_tag("from", &t.from_name)
                            .with_field_tag("from", &t.from_email);
                        if let Some(tag) = &t.tag {
                            row = row.badge(tag, Tone::Neutral).with_field_tag("tag", tag);
                        }
                        row
                    })
                    .collect();
                let senders: Vec<String> = store
                    .threads
                    .iter()
                    .filter(|t| !t.archived)
                    .map(|t| t.from_name.split_whitespace().next().unwrap_or(&t.from_name).to_string())
                    .collect();
                let tags = vec![
                    FilterTagDef::boolean("unread", "Unread threads"),
                    FilterTagDef::boolean("starred", "Starred threads"),
                    FilterTagDef::valued("from", "Sender", senders),
                    FilterTagDef::valued(
                        "tag",
                        "Category",
                        vec!["Design".into(), "Engine".into(), "Architecture".into(), "Data".into()],
                    ),
                ];
                Some((rows, tags))
            }
            PanelState::FilesDir { dir_path, .. } => {
                let rows = store
                    .files
                    .iter()
                    .filter(|f| !f.deleted && f.parent_dir == *dir_path)
                    .map(|f| {
                        let target = if f.is_dir {
                            NavTarget::new("files.dir", &f.path, &f.name)
                        } else {
                            NavTarget::new("files.card", &f.path, &f.name)
                        };
                        let mut row = ListRow::new(&f.path, &f.name)
                            .subtitle(&f.summary)
                            .meta(format!("{} · {}", f.size, f.modified))
                            .target(target)
                            .search_blob(format!("{} {}", f.path, f.preview_content))
                            .with_bool_tag("dir", f.is_dir)
                            .with_bool_tag("recent", f.modified_recently);
                        if f.is_dir {
                            row = row.badge("DIR", Tone::Strong);
                        } else if let Some(ext) = &f.ext {
                            row = row.badge(ext.to_uppercase(), Tone::Neutral).with_field_tag("ext", ext);
                        }
                        row
                    })
                    .collect();
                let tags = vec![
                    FilterTagDef::boolean("dir", "Directories"),
                    FilterTagDef::boolean("recent", "Modified recently"),
                    FilterTagDef::valued("ext", "Extension", vec!["rs".into(), "md".into(), "toml".into()]),
                ];
                Some((rows, tags))
            }
            PanelState::ContactsList { .. } => {
                let rows = store
                    .contacts
                    .iter()
                    .map(|c| {
                        ListRow::new(&c.id, &c.name)
                            .subtitle(&c.role)
                            .meta(&c.location)
                            .target(NavTarget::new("contacts.card", &c.id, &c.name))
                            .search_blob(format!("{} {}", c.email, c.notes))
                            .with_field_tag("loc", &c.location)
                            .with_field_tag("role", &c.role)
                    })
                    .collect();
                let locs = store.contacts.iter().map(|c| c.location.clone()).collect();
                let tags = vec![
                    FilterTagDef::valued("loc", "City", locs),
                    FilterTagDef::valued(
                        "role",
                        "Role",
                        vec!["Design".into(), "Systems".into(), "Database".into(), "Mobile".into()],
                    ),
                ];
                Some((rows, tags))
            }
            PanelState::NotesIndex { .. } => {
                let rows = store
                    .notes
                    .iter()
                    .map(|n| {
                        let mut row = ListRow::new(&n.id, &n.title)
                            .subtitle(n.tags.iter().map(|t| format!("#{}", t)).collect::<Vec<_>>().join("  "))
                            .meta(&n.updated)
                            .badge(format!("{} links", n.backlinks.len()), Tone::Neutral)
                            .target(NavTarget::new("notes.doc", &n.id, &n.title))
                            .search_blob(&n.initial_body)
                            .with_bool_tag("linked", !n.backlinks.is_empty());
                        for t in &n.tags {
                            row = row.with_field_tag("tag", t);
                        }
                        row
                    })
                    .collect();
                let tags = vec![
                    FilterTagDef::boolean("linked", "With backlinks"),
                    FilterTagDef::valued(
                        "tag",
                        "Tag",
                        vec!["core".into(), "ui-language".into(), "visual".into(), "testing".into()],
                    ),
                ];
                Some((rows, tags))
            }
            PanelState::NoteBacklinks { note_id, .. } => {
                let backlinks = store
                    .notes
                    .iter()
                    .find(|n| n.id == *note_id)
                    .map(|n| n.backlinks.clone())
                    .unwrap_or_default();
                let rows = backlinks
                    .iter()
                    .enumerate()
                    .map(|(i, (title, kind, arg))| {
                        let group = kind.split('.').next().unwrap_or("link").to_string();
                        ListRow::new(format!("bl-{}", i), title)
                            .subtitle(format!("{}({})", kind, arg))
                            .meta("ref")
                            .badge(group.to_uppercase(), Tone::Neutral)
                            .target(NavTarget::new(kind, arg, title))
                            .with_field_tag("kind", &group)
                    })
                    .collect();
                let tags = vec![FilterTagDef::valued(
                    "kind",
                    "App kind",
                    vec!["mail".into(), "tasks".into(), "agent".into()],
                )];
                Some((rows, tags))
            }
            PanelState::RoadmapIndex { .. } => {
                let rows = store
                    .milestones
                    .iter()
                    .map(|m| {
                        ListRow::new(&m.id, &m.title)
                            .subtitle(&m.summary)
                            .meta(&m.owner)
                            .badge(&m.phase, Tone::Strong)
                            .target(NavTarget::new("tasks.milestone", &m.id, &m.title))
                            .with_field_tag("phase", &m.phase)
                            .with_field_tag("owner", &m.owner)
                    })
                    .collect();
                let tags = vec![
                    FilterTagDef::valued("phase", "Phase", vec!["Active".into(), "Review".into()]),
                    FilterTagDef::valued("owner", "Owner", vec!["Shell".into(), "Spec".into()]),
                ];
                Some((rows, tags))
            }
            PanelState::MilestoneDetail { tasks, .. } => {
                let rows = tasks
                    .current()
                    .iter()
                    .map(|t| {
                        ListRow::new(&t.id, &t.label)
                            .subtitle(&t.detail)
                            .checked(t.checked)
                            .badge(&t.area, Tone::Neutral)
                            .with_bool_tag("done", t.checked)
                            .with_bool_tag("open", !t.checked)
                            .with_field_tag("area", &t.area)
                    })
                    .collect();
                let tags = vec![
                    FilterTagDef::boolean("done", "Completed tasks"),
                    FilterTagDef::boolean("open", "Open tasks"),
                    FilterTagDef::valued(
                        "area",
                        "Area",
                        vec!["macOS".into(), "Visual".into(), "Sidebar".into(), "Overview".into(), "Testing".into()],
                    ),
                ];
                Some((rows, tags))
            }
            PanelState::SqlTables { .. } => {
                let rows = store
                    .sql_tables
                    .iter()
                    .map(|t| {
                        ListRow::new(&t.name, &t.name)
                            .subtitle(&t.description)
                            .meta(&t.size_label)
                            .badge(format!("{} rows", t.row_count), Tone::Neutral)
                            .target(NavTarget::new("sql.query", &t.name, format!("SELECT * FROM {}", t.name)))
                            .search_blob(&t.schema_sql)
                    })
                    .collect();
                Some((rows, Vec::new()))
            }
            PanelState::SqlQueryView { table_name, .. } => {
                let tbl = store
                    .sql_tables
                    .iter()
                    .find(|t| t.name == *table_name)
                    .or_else(|| store.sql_tables.first())?;
                let rows = tbl
                    .rows
                    .iter()
                    .enumerate()
                    .map(|(i, cells)| {
                        ListRow::new(format!("row-{}", i), cells.first().cloned().unwrap_or_default())
                            .cells(cells.clone())
                            .target(NavTarget::new(
                                "sql.row",
                                format!("{}:{}", tbl.name, i),
                                format!("{} #{}", tbl.name, i + 1),
                            ))
                    })
                    .collect();
                Some((rows, Vec::new()))
            }
            PanelState::AgentSessions { .. } => {
                let rows = store
                    .agent_sessions
                    .iter()
                    .map(|s| {
                        ListRow::new(&s.id, &s.title)
                            .subtitle(&s.summary)
                            .meta(&s.model)
                            .badge(&s.status, Tone::Neutral)
                            .target(NavTarget::new("agent.session", &s.id, &s.title))
                            .search_blob(&s.attached_context)
                            .with_field_tag("status", &s.status)
                            .with_field_tag("model", &s.model)
                    })
                    .collect();
                let tags = vec![
                    FilterTagDef::valued("status", "Status", vec!["Ready".into(), "Idle".into()]),
                    FilterTagDef::valued("model", "Model", vec!["Claude".into(), "Gemini".into()]),
                ];
                Some((rows, tags))
            }
            PanelState::EffectsLog { .. } => {
                let rows = effects
                    .records()
                    .iter()
                    .rev()
                    .map(|rec| {
                        let failed = rec.status.is_failed();
                        let subtitle = match &rec.status {
                            EffectStatus::Applied => rec.subtitle.clone(),
                            EffectStatus::Failed(err) => format!("ERROR · {}", err),
                        };
                        ListRow::new(format!("eff-{}", rec.id), &rec.summary)
                            .subtitle(subtitle)
                            .meta(format!("#{}", rec.id))
                            .badge(
                                rec.status.badge_label(),
                                if failed { Tone::Alert } else { Tone::Neutral },
                            )
                            .target(NavTarget::new(
                                "system.effect_detail",
                                rec.id.to_string(),
                                format!("Effect #{}", rec.id),
                            ))
                            .search_blob(format!(
                                "{} {} {} {}",
                                rec.kind, rec.category, rec.summary, rec.subtitle
                            ))
                            .with_bool_tag("failed", failed)
                            .with_bool_tag("applied", !failed)
                            .with_bool_tag(&rec.category, true)
                            .with_field_tag("kind", &rec.kind)
                    })
                    .collect();
                let tags = vec![
                    FilterTagDef::boolean("failed", "Failed effects"),
                    FilterTagDef::boolean("mail", "Mail effects"),
                    FilterTagDef::boolean("note", "Note effects"),
                    FilterTagDef::boolean("files", "File effects"),
                    FilterTagDef::boolean("clipboard", "Clipboard effects"),
                    FilterTagDef::boolean("system", "System effects"),
                ];
                Some((rows, tags))
            }
            _ => None,
        }
    }

    pub fn is_filter_focused(&self) -> bool {
        self.list_state().is_some_and(|l| l.filter_focused)
    }

    pub fn is_editable(&self) -> bool {
        matches!(
            self.state,
            PanelState::NoteEditor { .. } | PanelState::MailDraft { sent: false, .. }
        )
    }

    pub fn supports_local_undo(&self) -> bool {
        matches!(
            self.state,
            PanelState::NoteEditor { .. }
                | PanelState::MailDraft { .. }
                | PanelState::MilestoneDetail { .. }
        )
    }

    pub fn editor_text(&self) -> Option<&str> {
        match &self.state {
            PanelState::NoteEditor { body, .. } => Some(body.current().as_str()),
            PanelState::MailDraft { body, .. } => Some(body.current().as_str()),
            _ => None,
        }
    }

    pub fn set_editor_text(&mut self, next: String) -> bool {
        match &mut self.state {
            PanelState::NoteEditor { body, .. } => {
                body.commit(next);
                true
            }
            PanelState::MailDraft { body, sent, .. } if !*sent => {
                body.commit(next);
                true
            }
            _ => false,
        }
    }

    pub fn local_undo(&mut self) -> Result<String, String> {
        match &mut self.state {
            PanelState::NoteEditor { body, title, .. } => {
                if body.undo() {
                    Ok(format!("Undid edit in \"{}\"", title))
                } else {
                    Err(format!("Nothing to undo in \"{}\"", title))
                }
            }
            PanelState::MailDraft { body, subject, .. } => {
                if body.undo() {
                    Ok(format!("Undid edit in \"{}\"", subject))
                } else {
                    Err("Nothing to undo in draft".into())
                }
            }
            PanelState::MilestoneDetail { tasks, .. } => {
                if tasks.undo() {
                    Ok("Undid task change".into())
                } else {
                    Err("No task edits to undo".into())
                }
            }
            _ => Err("No local undo here — use Cmd+[ / Cmd+] for navigation history".into()),
        }
    }

    pub fn local_redo(&mut self) -> Result<String, String> {
        match &mut self.state {
            PanelState::NoteEditor { body, title, .. } => {
                if body.redo() {
                    Ok(format!("Redid edit in \"{}\"", title))
                } else {
                    Err(format!("Nothing to redo in \"{}\"", title))
                }
            }
            PanelState::MailDraft { body, subject, .. } => {
                if body.redo() {
                    Ok(format!("Redid edit in \"{}\"", subject))
                } else {
                    Err("Nothing to redo in draft".into())
                }
            }
            PanelState::MilestoneDetail { tasks, .. } => {
                if tasks.redo() {
                    Ok("Redid task change".into())
                } else {
                    Err("No task edits to redo".into())
                }
            }
            _ => Err("No local redo here — use Cmd+] for forward history".into()),
        }
    }

    pub fn move_selection(
        &mut self,
        delta: isize,
        extend_marks: bool,
        store: &DemoStore,
        effects: &EffectLog,
    ) -> Option<NavTarget> {
        if let Some((rows, tags)) = self.list_source(store, effects) {
            return self
                .list_state_mut()
                .and_then(|ls| ls.step_cursor(delta, extend_marks, &rows, &tags));
        }
        None
    }

    pub fn select_list_key(
        &mut self,
        row_key: &str,
        shift_range: bool,
        cmd_toggle: bool,
        store: &DemoStore,
        effects: &EffectLog,
    ) -> Option<NavTarget> {
        if let Some((rows, tags)) = self.list_source(store, effects) {
            return self
                .list_state_mut()
                .and_then(|ls| ls.select_by_key(row_key, shift_range, cmd_toggle, &rows, &tags));
        }
        None
    }

    pub fn current_selection_target(
        &self,
        store: &DemoStore,
        effects: &EffectLog,
    ) -> Option<NavTarget> {
        if let Some((rows, tags)) = self.list_source(store, effects) {
            return self
                .list_state()
                .and_then(|ls| ls.cursor_target(&rows, &tags));
        }
        None
    }

    pub fn execute_action(
        &mut self,
        action_id: &str,
        store: &mut DemoStore,
        effects: &EffectLog,
    ) -> ActionOutcome {
        if action_id == "width.narrow" {
            let next = PanelWidth::new(self.max_width.units().saturating_sub(2));
            self.max_width = next;
            return ActionOutcome::notify(format!("Width {}/12u", next.units()), Tone::Neutral);
        }
        if action_id == "width.widen" {
            let next = PanelWidth::new(self.max_width.units().saturating_add(2));
            self.max_width = next;
            return ActionOutcome::notify(format!("Width {}/12u", next.units()), Tone::Neutral);
        }

        if action_id == "list.filter"
            && let Some(ls) = self.list_state_mut()
        {
            ls.focus_filter();
            return ActionOutcome::none();
        }
        if action_id == "list.mark_all"
            && let Some((rows, tags)) = self.list_source(store, effects)
            && let Some(ls) = self.list_state_mut()
        {
            let (all_on, count) = ls.toggle_mark_all_matching(&rows, &tags);
            return ActionOutcome::notify(
                if all_on {
                    format!("Marked {} item(s)", count)
                } else {
                    "Cleared marks".into()
                },
                Tone::Neutral,
            );
        }
        if action_id == "list.clear_marks"
            && let Some(ls) = self.list_state_mut()
        {
            let n = ls.clear_marks();
            return ActionOutcome::notify(format!("Cleared {} mark(s)", n), Tone::Neutral);
        }
        if action_id == "list.open"
            && let Some(target) = self.current_selection_target(store, effects)
        {
            return ActionOutcome::open_child(target, false);
        }

        match &mut self.state {
            PanelState::MailInbox { .. } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let targets = self
                    .list_state()
                    .map(|ls| ls.action_target_keys(&rows, &tags))
                    .unwrap_or_default();

                match action_id {
                    "inbox.compose" => ActionOutcome::open_child(
                        NavTarget::new("mail.draft", "new", "New Email Draft"),
                        false,
                    ),
                    "inbox.batch_archive" => {
                        let mut archived_ids = Vec::new();
                        for t in &mut store.threads {
                            if targets.contains(&t.id) && !t.archived {
                                t.archived = true;
                                t.unread = false;
                                archived_ids.push(t.id.clone());
                            }
                        }
                        let next_target = self
                            .list_state_mut()
                            .and_then(|ls| ls.advance_past_removed(&archived_ids, &rows, &tags));
                        if archived_ids.is_empty() {
                            ActionOutcome::none()
                        } else {
                            ActionOutcome::advance_preview(next_target)
                                .with_effect(Effect::ArchiveThreads {
                                    thread_ids: archived_ids,
                                })
                        }
                    }
                    "inbox.batch_read" => {
                        if let Some(ls) = self.list_state_mut() {
                            ls.retain_cursor();
                        }
                        let mut count = 0;
                        for t in &mut store.threads {
                            if targets.contains(&t.id) {
                                t.unread = false;
                                count += 1;
                            }
                        }
                        if let Some(ls) = self.list_state_mut() {
                            for k in &targets {
                                ls.marks.remove(k);
                            }
                        }
                        ActionOutcome::notify(format!("Marked {} read", count), Tone::Neutral)
                    }
                    "inbox.batch_star" => {
                        let mut count = 0;
                        for t in &mut store.threads {
                            if targets.contains(&t.id) {
                                t.starred = !t.starred;
                                count += 1;
                            }
                        }
                        if let Some(ls) = self.list_state_mut() {
                            for k in &targets {
                                ls.marks.remove(k);
                            }
                        }
                        ActionOutcome::notify(format!("Toggled star on {}", count), Tone::Neutral)
                    }
                    "inbox.restore_archived" => {
                        let mut count = 0;
                        for t in &mut store.threads {
                            if t.archived {
                                t.archived = false;
                                count += 1;
                            }
                        }
                        ActionOutcome::notify(format!("Restored {}", count), Tone::Neutral)
                    }
                    _ => ActionOutcome::none(),
                }
            }
            PanelState::FilesDir { .. } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let targets = self
                    .list_state()
                    .map(|ls| ls.action_target_keys(&rows, &tags))
                    .unwrap_or_default();

                match action_id {
                    "files.batch_delete" => {
                        let mut removed = Vec::new();
                        for f in &mut store.files {
                            if targets.contains(&f.path) && !f.is_dir {
                                f.deleted = true;
                                removed.push(f.path.clone());
                            }
                        }
                        let next_target = self
                            .list_state_mut()
                            .and_then(|ls| ls.advance_past_removed(&removed, &rows, &tags));
                        if removed.is_empty() {
                            ActionOutcome::notify("Select files to remove", Tone::Alert)
                        } else {
                            ActionOutcome::advance_preview(next_target)
                                .with_effect(Effect::DeleteFiles { paths: removed })
                        }
                    }
                    "files.restore_all" => {
                        let mut count = 0;
                        for f in &mut store.files {
                            if f.deleted {
                                f.deleted = false;
                                count += 1;
                            }
                        }
                        ActionOutcome::notify(format!("Restored {} file(s)", count), Tone::Neutral)
                    }
                    _ => ActionOutcome::none(),
                }
            }
            PanelState::ContactsList { .. } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let targets = self
                    .list_state()
                    .map(|ls| ls.action_target_keys(&rows, &tags))
                    .unwrap_or_default();
                match action_id {
                    "contacts.batch_email" => {
                        let emails: Vec<String> = store
                            .contacts
                            .iter()
                            .filter(|c| targets.contains(&c.id))
                            .map(|c| c.email.clone())
                            .collect();
                        if let Some(ls) = self.list_state_mut() {
                            ls.clear_marks();
                        }
                        ActionOutcome::open_child(
                            NavTarget::new(
                                "mail.draft",
                                format!("group:{}", emails.join(", ")),
                                format!("Draft ({})", emails.len()),
                            ),
                            false,
                        )
                    }
                    _ => ActionOutcome::none(),
                }
            }
            PanelState::MailThread { thread_id } => {
                let tid = thread_id.clone();
                match action_id {
                    "thread.reply" => ActionOutcome::open_child(
                        NavTarget::new("mail.draft", &tid, "Reply Draft"),
                        false,
                    ),
                    "thread.contact" => store
                        .threads
                        .iter()
                        .find(|t| t.id == tid)
                        .map(|t| {
                            ActionOutcome::open_child(
                                NavTarget::new("contacts.card", &t.from_contact_id, &t.from_name),
                                false,
                            )
                        })
                        .unwrap_or_else(ActionOutcome::none),
                    "thread.toggle_star" => {
                        if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
                            t.starred = !t.starred;
                            ActionOutcome::notify(
                                if t.starred { "Starred thread" } else { "Unstarred thread" },
                                Tone::Neutral,
                            )
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    "thread.toggle_read" => {
                        if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
                            t.unread = !t.unread;
                            ActionOutcome::notify(
                                if t.unread { "Marked unread" } else { "Marked read" },
                                Tone::Neutral,
                            )
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    "thread.archive" => {
                        if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
                            t.archived = true;
                            t.unread = false;
                            ActionOutcome::item_removed(tid.clone())
                                .with_effect(Effect::ArchiveThreads {
                                    thread_ids: vec![tid],
                                })
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    _ => ActionOutcome::none(),
                }
            }
            PanelState::MailDraft {
                to,
                subject,
                body,
                sent,
            } => match action_id {
                "draft.send" => {
                    *sent = true;
                    let effect = Effect::SendMail {
                        to: to.clone(),
                        subject: subject.clone(),
                        body: body.current().clone(),
                    };
                    ActionOutcome::notify(format!("Sent to {}", to), Tone::Strong)
                        .with_effect(effect)
                }
                "draft.append_bullet" => {
                    let mut next = body.current().clone();
                    next.push_str("\n- Follow-up: verified headless suite & monochrome layout.");
                    body.commit(next);
                    ActionOutcome::notify("Appended line (Cmd+Z undoes locally)", Tone::Neutral)
                }
                "draft.undo" => match self.local_undo() {
                    Ok(m) => ActionOutcome::notify(m, Tone::Neutral),
                    Err(m) => ActionOutcome::notify(m, Tone::Alert),
                },
                "draft.redo" => match self.local_redo() {
                    Ok(m) => ActionOutcome::notify(m, Tone::Neutral),
                    Err(m) => ActionOutcome::notify(m, Tone::Alert),
                },
                _ => ActionOutcome::none(),
            },
            PanelState::ContactCard { contact_id } => {
                let cid = contact_id.clone();
                match action_id {
                    "contact.open_thread" => store
                        .contacts
                        .iter()
                        .find(|c| c.id == cid)
                        .and_then(|c| c.primary_thread_id.as_ref())
                        .map(|tid| {
                            ActionOutcome::open_child(
                                NavTarget::new("mail.thread", tid, "Recent Thread"),
                                false,
                            )
                        })
                        .unwrap_or_else(ActionOutcome::none),
                    "contact.compose" => store
                        .contacts
                        .iter()
                        .find(|c| c.id == cid)
                        .map(|c| {
                            ActionOutcome::open_child(
                                NavTarget::new("mail.draft", "new", format!("Mail {}", c.name)),
                                false,
                            )
                        })
                        .unwrap_or_else(ActionOutcome::none),
                    _ => ActionOutcome::none(),
                }
            }
            PanelState::NoteEditor {
                note_id,
                title,
                body,
                saved_body,
            } => match action_id {
                "note.save" => {
                    *saved_body = body.current().clone();
                    let bytes = saved_body.len();
                    if let Some(n) = store.notes.iter_mut().find(|n| n.id == *note_id) {
                        n.initial_body = saved_body.clone();
                        n.updated = "Just now".into();
                    }
                    ActionOutcome::notify(format!("Saved \"{}\"", title), Tone::Strong).with_effect(
                        Effect::SaveNote {
                            note_id: note_id.clone(),
                            title: title.clone(),
                            bytes,
                        },
                    )
                }
                "note.append_thought" => {
                    let mut next = body.current().clone();
                    next.push_str("\n\n— Added revision (Cmd+Z undoes locally).");
                    body.commit(next);
                    ActionOutcome::notify("Appended line (Cmd+Z undoes locally)", Tone::Neutral)
                }
                "note.backlinks" => ActionOutcome::open_child(
                    NavTarget::new("notes.backlinks", note_id.clone(), "Backlinks"),
                    true,
                ),
                "note.undo" => match self.local_undo() {
                    Ok(m) => ActionOutcome::notify(m, Tone::Neutral),
                    Err(m) => ActionOutcome::notify(m, Tone::Alert),
                },
                "note.redo" => match self.local_redo() {
                    Ok(m) => ActionOutcome::notify(m, Tone::Neutral),
                    Err(m) => ActionOutcome::notify(m, Tone::Alert),
                },
                _ => ActionOutcome::none(),
            },
            PanelState::MilestoneDetail { .. } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let targets = self
                    .list_state()
                    .map(|ls| ls.action_target_keys(&rows, &tags))
                    .unwrap_or_default();
                match action_id {
                    "milestone.toggle_task" => {
                        if let PanelState::MilestoneDetail { tasks, list, .. } = &mut self.state {
                            let mut next = tasks.current().clone();
                            let mut toggled = 0;
                            for item in &mut next {
                                if targets.contains(&item.id) {
                                    item.checked = !item.checked;
                                    toggled += 1;
                                }
                            }
                            if toggled > 0 {
                                tasks.commit(next);
                                list.clear_marks();
                                ActionOutcome::notify(
                                    format!("Toggled {} task(s) (Cmd+Z undoes locally)", toggled),
                                    Tone::Neutral,
                                )
                            } else {
                                ActionOutcome::none()
                            }
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    "milestone.add_task" => {
                        if let PanelState::MilestoneDetail { tasks, .. } = &mut self.state {
                            let mut next = tasks.current().clone();
                            let n = next.len() + 1;
                            next.push(TaskEntry {
                                id: format!("t-new-{}", n),
                                label: format!("Iteration item #{}", n),
                                detail: "Supports panel-local Cmd+Z".into(),
                                checked: false,
                                area: "Next".into(),
                            });
                            tasks.commit(next);
                            ActionOutcome::notify("Added task (Cmd+Z undoes locally)", Tone::Neutral)
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    "milestone.undo" => match self.local_undo() {
                        Ok(m) => ActionOutcome::notify(m, Tone::Neutral),
                        Err(m) => ActionOutcome::notify(m, Tone::Alert),
                    },
                    "milestone.redo" => match self.local_redo() {
                        Ok(m) => ActionOutcome::notify(m, Tone::Neutral),
                        Err(m) => ActionOutcome::notify(m, Tone::Alert),
                    },
                    _ => ActionOutcome::none(),
                }
            }
            PanelState::AgentConversation { session_id } => {
                let sid = session_id.clone();
                match action_id {
                    "agent.ask_followup" => {
                        if let Some(s) = store.agent_sessions.iter_mut().find(|s| s.id == sid) {
                            let n = s.turns.len() + 1;
                            s.turns.push(FeedEntry {
                                id: format!("at-{}", n),
                                author: "Shell Auditor".into(),
                                role: Some("Live check".into()),
                                timestamp: "Just now".into(),
                                body: "All invariants verified: 6 bricks, true monochrome, live sidebar navigation, isolated effects.".into(),
                                emphasized: true,
                            });
                            ActionOutcome::notify("Audit turn appended", Tone::Neutral)
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    _ => ActionOutcome::none(),
                }
            }
            PanelState::EffectsLog { .. } => match action_id {
                "effects.retry_failed" => ActionOutcome {
                    effect_action: ActionEffect::RetryAllFailedEffects,
                    emitted: Vec::new(),
                },
                "effects.simulate_error" => ActionOutcome {
                    effect_action: ActionEffect::SimulateSyncError,
                    emitted: Vec::new(),
                },
                _ => ActionOutcome::none(),
            },
            PanelState::EffectDetail { effect_id } => {
                let eid = *effect_id;
                match action_id {
                    "effect.retry" => ActionOutcome {
                        effect_action: ActionEffect::RetryEffect(eid),
                        emitted: Vec::new(),
                    },
                    "effect.copy_payload" => {
                        if let Some(rec) = effects.record_by_id(eid) {
                            ActionOutcome::none().with_effect(Effect::CopyToClipboard {
                                label: format!("Effect #{}", eid),
                                text: rec.effect.payload_text(),
                            })
                        } else {
                            ActionOutcome::none()
                        }
                    }
                    _ => ActionOutcome::none(),
                }
            }
            _ => ActionOutcome::none(),
        }
    }

    pub fn render_view(&self, store: &DemoStore, effects: &EffectLog) -> PanelView {
        let mut view = match &self.state {
            PanelState::MailInbox { list } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                let unread_count = store.threads.iter().filter(|t| !t.archived && t.unread).count();
                let archived_count = store.threads.iter().filter(|t| t.archived).count();
                let marks = vm.marked_count;

                let mut stats = vec![
                    InlineStat {
                        label: "unread".into(),
                        value: unread_count.to_string(),
                        tone: if unread_count > 0 { Tone::Signal } else { Tone::Neutral },
                    },
                    InlineStat {
                        label: "shown".into(),
                        value: format!("{}/{}", vm.matched_count, vm.total_count),
                        tone: Tone::Neutral,
                    },
                ];
                if marks > 0 {
                    stats.push(InlineStat {
                        label: "marked".into(),
                        value: marks.to_string(),
                        tone: Tone::Strong,
                    });
                }

                let mut actions = vec![
                    PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                    PanelAction::new("list.filter", "Filter").shortcut("/"),
                    PanelAction::new("inbox.compose", "Compose").shortcut("c"),
                ];
                if marks > 0 {
                    actions.push(
                        PanelAction::new("inbox.batch_archive", format!("Archive ({})", marks))
                            .shortcut("e")
                            .tone(Tone::Alert),
                    );
                    actions.push(
                        PanelAction::new("inbox.batch_read", format!("Read ({})", marks)).shortcut("m"),
                    );
                    actions.push(
                        PanelAction::new("inbox.batch_star", format!("Star ({})", marks)).shortcut("s"),
                    );
                    actions.push(
                        PanelAction::new("list.clear_marks", format!("Clear ({})", marks)).shortcut("Esc"),
                    );
                } else {
                    actions.push(PanelAction::new("list.mark_all", "Mark All").shortcut("⌘A"));
                }
                if archived_count > 0 {
                    actions.push(
                        PanelAction::new("inbox.restore_archived", format!("Restore ({})", archived_count))
                            .shortcut("x"),
                    );
                }

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Mail Inbox".into(),
                    eyebrow: "MAIL".into(),
                    title: "inbox".into(),
                    about: format!("Primary inbox ({} unread, {} marked)", unread_count, marks),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("MAIL".into()),
                            title: "inbox".into(),
                            stats,
                        },
                        Brick::ListView(vm),
                    ]),
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "list_inbox_threads".into(),
                        sql: "SELECT id, subject, sender_id, unread, starred, updated_at FROM mail_threads WHERE archived = 0 ORDER BY updated_at DESC;".into(),
                        rows_returned: rows.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::FilesDir { dir_path, list } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                let marks = vm.marked_count;
                let deleted_count = store.files.iter().filter(|f| f.deleted).count();
                let dir_name = dir_path.rsplit('/').next().unwrap_or("files");

                let mut actions = vec![
                    PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                    PanelAction::new("list.filter", "Filter").shortcut("/"),
                ];
                if marks > 0 {
                    actions.push(
                        PanelAction::new("files.batch_delete", format!("Remove ({})", marks))
                            .shortcut("d")
                            .tone(Tone::Alert),
                    );
                    actions.push(
                        PanelAction::new("list.clear_marks", format!("Clear ({})", marks)).shortcut("Esc"),
                    );
                } else {
                    actions.push(PanelAction::new("list.mark_all", "Mark All").shortcut("⌘A"));
                }
                if deleted_count > 0 {
                    actions.push(
                        PanelAction::new("files.restore_all", format!("Restore ({})", deleted_count))
                            .shortcut("x"),
                    );
                }

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Files".into(),
                    eyebrow: "FILES".into(),
                    title: format!("{}/", dir_name),
                    about: format!("Directory {} ({} entries)", dir_path, rows.len()),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some(dir_path.to_uppercase()),
                            title: format!("{}/", dir_name),
                            stats: vec![InlineStat {
                                label: "entries".into(),
                                value: rows.len().to_string(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::ListView(vm),
                    ]),
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "dir_entries".into(),
                        sql: format!("SELECT path, is_dir, ext, size FROM fs_entries WHERE parent = '{}';", dir_path),
                        rows_returned: rows.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::FileCard { file_path } => {
                let file = store.files.iter().find(|f| f.path == *file_path);
                match file {
                    Some(f) => PanelView {
                        id: self.id,
                        key: self.key.clone(),
                        kind_label: "File".into(),
                        eyebrow: "FILE".into(),
                        title: f.name.clone(),
                        about: format!("{} ({})", f.path, f.size),
                        max_width: self.max_width,
                        document: UiDocument::new(vec![
                            Brick::Header {
                                eyebrow: Some(f.ext.as_deref().unwrap_or("FILE").to_uppercase()),
                                title: f.name.clone(),
                                stats: vec![
                                    InlineStat {
                                        label: "size".into(),
                                        value: f.size.clone(),
                                        tone: Tone::Neutral,
                                    },
                                    InlineStat {
                                        label: "mod".into(),
                                        value: f.modified.clone(),
                                        tone: Tone::Neutral,
                                    },
                                ],
                            },
                            Brick::Meta(vec![
                                MetaEntry {
                                    key: "PATH".into(),
                                    value: f.path.clone(),
                                    link: None,
                                },
                                MetaEntry {
                                    key: "NOTE".into(),
                                    value: f.summary.clone(),
                                    link: None,
                                },
                            ]),
                            Brick::Text(vec![TextRunBlock {
                                kind: TextKind::Code {
                                    language: f.ext.clone().unwrap_or_else(|| "TXT".into()).to_uppercase(),
                                    caption: Some("SOURCE".into()),
                                },
                                content: f.preview_content.clone(),
                            }]),
                        ]),
                        actions: Vec::new(),
                        sql_queries: vec![SqlQuery {
                            name: "stat_file".into(),
                            sql: format!("SELECT * FROM fs_entries WHERE path = '{}';", f.path),
                            rows_returned: 1,
                        }],
                        supports_local_undo: false,
                        is_editable: false,
                    },
                    None => empty_panel_view(self, "File not found"),
                }
            }
            PanelState::MailThread { thread_id } => {
                let Some(t) = store.threads.iter().find(|t| t.id == *thread_id) else {
                    return empty_panel_view(self, "Thread not found");
                };
                let status_text = match (t.archived, t.unread, t.starred) {
                    (true, _, _) => "Archived",
                    (false, true, true) => "Unread · Starred",
                    (false, true, false) => "Unread",
                    (false, false, true) => "Read · Starred",
                    (false, false, false) => "Read",
                };
                let feed: Vec<FeedEntry> = t
                    .messages
                    .iter()
                    .map(|m| FeedEntry {
                        id: m.id.clone(),
                        author: m.sender.clone(),
                        role: Some(m.role.clone()),
                        timestamp: m.timestamp.clone(),
                        body: m.body.clone(),
                        emphasized: m.sender == "You",
                    })
                    .collect();

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Mail Thread".into(),
                    eyebrow: "THREAD".into(),
                    title: t.subject.clone(),
                    about: format!("Thread from {} ({} messages)", t.from_name, t.messages.len()),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some(t.tag.as_deref().unwrap_or("THREAD").to_uppercase()),
                            title: t.subject.clone(),
                            stats: vec![InlineStat {
                                label: "messages".into(),
                                value: t.messages.len().to_string(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::Meta(vec![
                            MetaEntry {
                                key: "FROM".into(),
                                value: format!("{} <{}>", t.from_name, t.from_email),
                                link: Some(NavTarget::new("contacts.card", &t.from_contact_id, &t.from_name)),
                            },
                            MetaEntry {
                                key: "STATUS".into(),
                                value: status_text.into(),
                                link: None,
                            },
                        ]),
                        Brick::Feed(feed),
                    ]),
                    actions: vec![
                        PanelAction::new("thread.reply", "Reply")
                            .shortcut("r")
                            .preview_shortcut("⇧R")
                            .tone(Tone::Strong),
                        PanelAction::new("thread.toggle_star", if t.starred { "Unstar" } else { "Star" })
                            .shortcut("s")
                            .preview_shortcut("⇧S"),
                        PanelAction::new("thread.toggle_read", if t.unread { "Read" } else { "Unread" })
                            .shortcut("m")
                            .preview_shortcut("⇧M"),
                        PanelAction::new("thread.contact", "Sender")
                            .shortcut("p")
                            .preview_shortcut("⇧P"),
                        PanelAction::new("thread.archive", "Archive")
                            .shortcut("e")
                            .preview_shortcut("⇧E")
                            .tone(Tone::Alert)
                            .enabled(!t.archived),
                    ],
                    sql_queries: vec![
                        SqlQuery {
                            name: "load_thread".into(),
                            sql: format!("SELECT * FROM mail_threads WHERE id = '{}';", t.id),
                            rows_returned: 1,
                        },
                        SqlQuery {
                            name: "load_messages".into(),
                            sql: format!("SELECT id, sender, body, sent_at FROM mail_messages WHERE thread_id = '{}' ORDER BY sent_at;", t.id),
                            rows_returned: t.messages.len(),
                        },
                    ],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::MailDraft {
                to,
                subject,
                body,
                sent,
            } => {
                let status = if *sent {
                    "Sent".into()
                } else {
                    format!("undo {} · redo {}", body.undo_depth(), body.redo_depth())
                };
                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Draft".into(),
                    eyebrow: "DRAFT".into(),
                    title: subject.clone(),
                    about: format!("Draft to {}", to),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("COMPOSE".into()),
                            title: subject.clone(),
                            stats: vec![InlineStat {
                                label: "state".into(),
                                value: if *sent { "sent".into() } else { "draft".into() },
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::Meta(vec![MetaEntry {
                            key: "TO".into(),
                            value: to.clone(),
                            link: None,
                        }]),
                        Brick::Editor {
                            label: "BODY".into(),
                            content: body.current().clone(),
                            placeholder: "Write message...".into(),
                            status,
                            can_undo: body.can_undo(),
                            can_redo: body.can_redo(),
                        },
                    ]),
                    actions: vec![
                        PanelAction::new("draft.send", if *sent { "Sent" } else { "Send" })
                            .shortcut("⌘⏎")
                            .tone(Tone::Strong)
                            .enabled(!*sent),
                        PanelAction::new("draft.append_bullet", "Append")
                            .shortcut("a")
                            .enabled(!*sent),
                        PanelAction::new("draft.undo", "Undo")
                            .shortcut("⌘Z")
                            .enabled(body.can_undo() && !*sent),
                        PanelAction::new("draft.redo", "Redo")
                            .shortcut("⇧⌘Z")
                            .enabled(body.can_redo() && !*sent),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "load_draft".into(),
                        sql: format!("SELECT to_addr, subject, body FROM mail_drafts WHERE key = '{}';", self.key.arg),
                        rows_returned: 1,
                    }],
                    supports_local_undo: true,
                    is_editable: !*sent,
                }
            }
            PanelState::ContactsList { list } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                let marks = vm.marked_count;

                let mut actions = vec![
                    PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                    PanelAction::new("list.filter", "Filter").shortcut("/"),
                ];
                if marks > 0 {
                    actions.push(
                        PanelAction::new("contacts.batch_email", format!("Email ({})", marks))
                            .shortcut("c")
                            .tone(Tone::Strong),
                    );
                    actions.push(
                        PanelAction::new("list.clear_marks", format!("Clear ({})", marks)).shortcut("Esc"),
                    );
                }

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Contacts".into(),
                    eyebrow: "PEOPLE".into(),
                    title: "contacts".into(),
                    about: format!("{} people", store.contacts.len()),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("PEOPLE".into()),
                            title: "contacts".into(),
                            stats: vec![InlineStat {
                                label: "total".into(),
                                value: store.contacts.len().to_string(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::ListView(vm),
                    ]),
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "list_contacts".into(),
                        sql: "SELECT id, name, role, email, location FROM contacts ORDER BY name;".into(),
                        rows_returned: store.contacts.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::ContactCard { contact_id } => {
                let Some(c) = store.contacts.iter().find(|c| c.id == *contact_id) else {
                    return empty_panel_view(self, "Unknown contact");
                };
                let mut actions = vec![
                    PanelAction::new("contact.compose", "Mail")
                        .shortcut("c")
                        .preview_shortcut("⇧C")
                        .tone(Tone::Strong),
                ];
                if c.primary_thread_id.is_some() {
                    actions.push(
                        PanelAction::new("contact.open_thread", "Thread")
                            .shortcut("t")
                            .preview_shortcut("⇧T"),
                    );
                }
                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Contact".into(),
                    eyebrow: "PERSON".into(),
                    title: c.name.clone(),
                    about: format!("{} ({})", c.role, c.email),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("PERSON".into()),
                            title: c.name.clone(),
                            stats: Vec::new(),
                        },
                        Brick::Meta(vec![
                            MetaEntry {
                                key: "ROLE".into(),
                                value: c.role.clone(),
                                link: None,
                            },
                            MetaEntry {
                                key: "EMAIL".into(),
                                value: c.email.clone(),
                                link: None,
                            },
                            MetaEntry {
                                key: "CITY".into(),
                                value: c.location.clone(),
                                link: None,
                            },
                        ]),
                        Brick::Text(vec![TextRunBlock {
                            kind: TextKind::Body,
                            content: c.notes.clone(),
                        }]),
                    ]),
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "load_contact".into(),
                        sql: format!("SELECT * FROM contacts WHERE id = '{}';", c.id),
                        rows_returned: 1,
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::NotesIndex { list } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Notes".into(),
                    eyebrow: "NOTES".into(),
                    title: "notes".into(),
                    about: format!("{} documents", store.notes.len()),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("NOTES".into()),
                            title: "notes".into(),
                            stats: vec![InlineStat {
                                label: "docs".into(),
                                value: store.notes.len().to_string(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::ListView(vm),
                    ]),
                    actions: vec![
                        PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                        PanelAction::new("list.filter", "Filter").shortcut("/"),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "list_notes".into(),
                        sql: "SELECT id, title, updated_at FROM notes ORDER BY updated_at DESC;".into(),
                        rows_returned: store.notes.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::NoteEditor {
                note_id,
                title,
                body,
                saved_body,
            } => {
                let dirty = body.current() != saved_body;
                let words = body.current().split_whitespace().count();
                let status = format!(
                    "{} words · {} · undo {} / redo {}",
                    words,
                    if dirty { "modified" } else { "saved" },
                    body.undo_depth(),
                    body.redo_depth()
                );

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Note".into(),
                    eyebrow: "NOTE".into(),
                    title: title.clone(),
                    about: format!("Note '{}' ({} words)", title, words),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("NOTE · LOCAL ⌘Z".into()),
                            title: title.clone(),
                            stats: vec![InlineStat {
                                label: "words".into(),
                                value: words.to_string(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::Editor {
                            label: "DOCUMENT".into(),
                            content: body.current().clone(),
                            placeholder: "Write...".into(),
                            status,
                            can_undo: body.can_undo(),
                            can_redo: body.can_redo(),
                        },
                    ]),
                    actions: vec![
                        PanelAction::new("note.save", if dirty { "Save *" } else { "Saved" })
                            .shortcut("⌘S")
                            .tone(if dirty { Tone::Strong } else { Tone::Neutral })
                            .enabled(dirty),
                        PanelAction::new("note.append_thought", "Append").shortcut("a"),
                        PanelAction::new("note.backlinks", "Backlinks")
                            .shortcut("b")
                            .preview_shortcut("⇧B"),
                        PanelAction::new("note.undo", "Undo")
                            .shortcut("⌘Z")
                            .enabled(body.can_undo()),
                        PanelAction::new("note.redo", "Redo")
                            .shortcut("⇧⌘Z")
                            .enabled(body.can_redo()),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "load_note".into(),
                        sql: format!("SELECT id, title, body FROM notes WHERE id = '{}';", note_id),
                        rows_returned: 1,
                    }],
                    supports_local_undo: true,
                    is_editable: true,
                }
            }
            PanelState::NoteBacklinks { note_id, list } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Backlinks".into(),
                    eyebrow: "LINKS".into(),
                    title: "backlinks".into(),
                    about: format!("{} backlinks to {}", rows.len(), note_id),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("REFERENCES".into()),
                            title: "backlinks".into(),
                            stats: vec![InlineStat {
                                label: "refs".into(),
                                value: rows.len().to_string(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::ListView(vm),
                    ]),
                    actions: vec![PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong)],
                    sql_queries: vec![SqlQuery {
                        name: "load_backlinks".into(),
                        sql: format!("SELECT source_key, title FROM links WHERE target_id = '{}';", note_id),
                        rows_returned: rows.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::RoadmapIndex { list } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Roadmap".into(),
                    eyebrow: "TASKS".into(),
                    title: "roadmap".into(),
                    about: "Milestones and deliverables".into(),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("PLANNING".into()),
                            title: "roadmap".into(),
                            stats: vec![InlineStat {
                                label: "milestones".into(),
                                value: rows.len().to_string(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::ListView(vm),
                    ]),
                    actions: vec![
                        PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                        PanelAction::new("list.filter", "Filter").shortcut("/"),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "list_milestones".into(),
                        sql: "SELECT id, title, phase, owner FROM milestones;".into(),
                        rows_returned: rows.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::MilestoneDetail {
                milestone_id,
                list,
                tasks,
            } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                let ms = store.milestones.iter().find(|m| m.id == *milestone_id);
                let title = ms.map(|m| m.title.clone()).unwrap_or_else(|| "Milestone".into());
                let done = tasks.current().iter().filter(|t| t.checked).count();
                let total = tasks.current().len();
                let marks = vm.marked_count;

                let mut actions = vec![
                    PanelAction::new(
                        "milestone.toggle_task",
                        if marks > 0 {
                            format!("Toggle ({})", marks)
                        } else {
                            "Toggle Done".into()
                        },
                    )
                    .shortcut("t")
                    .tone(Tone::Strong),
                    PanelAction::new("milestone.add_task", "Add Task").shortcut("n"),
                    PanelAction::new("milestone.undo", "Undo")
                        .shortcut("⌘Z")
                        .enabled(tasks.can_undo()),
                    PanelAction::new("milestone.redo", "Redo")
                        .shortcut("⇧⌘Z")
                        .enabled(tasks.can_redo()),
                ];
                if marks > 0 {
                    actions.push(
                        PanelAction::new("list.clear_marks", format!("Clear ({})", marks)).shortcut("Esc"),
                    );
                }

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Milestone".into(),
                    eyebrow: "MILESTONE".into(),
                    title: title.clone(),
                    about: format!("{} ({}/{})", title, done, total),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("MILESTONE · LOCAL ⌘Z".into()),
                            title,
                            stats: vec![
                                InlineStat {
                                    label: "done".into(),
                                    value: format!("{}/{}", done, total),
                                    tone: Tone::Strong,
                                },
                                InlineStat {
                                    label: "undo".into(),
                                    value: tasks.undo_depth().to_string(),
                                    tone: Tone::Neutral,
                                },
                            ],
                        },
                        Brick::ListView(vm),
                    ]),
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "load_tasks".into(),
                        sql: format!("SELECT id, label, checked FROM tasks WHERE milestone_id = '{}';", milestone_id),
                        rows_returned: total,
                    }],
                    supports_local_undo: true,
                    is_editable: false,
                }
            }
            PanelState::SqlTables { list } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "SQL Tables".into(),
                    eyebrow: "SQL".into(),
                    title: "tables".into(),
                    about: "Local SQLite tables".into(),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("SQLITE".into()),
                            title: "tables".into(),
                            stats: vec![InlineStat {
                                label: "tables".into(),
                                value: rows.len().to_string(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::ListView(vm),
                    ]),
                    actions: vec![
                        PanelAction::new("list.open", "Query").shortcut("⏎").tone(Tone::Strong),
                        PanelAction::new("list.filter", "Filter").shortcut("/"),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "sqlite_master".into(),
                        sql: "SELECT name, sql FROM sqlite_master WHERE type = 'table';".into(),
                        rows_returned: rows.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::SqlQueryView { table_name, list } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                let query_sql = format!("SELECT * FROM {} LIMIT 50;", table_name);
                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "SQL Query".into(),
                    eyebrow: "QUERY".into(),
                    title: table_name.clone(),
                    about: format!("Query on '{}' ({} rows)", table_name, rows.len()),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("SQL QUERY".into()),
                            title: table_name.clone(),
                            stats: vec![InlineStat {
                                label: "rows".into(),
                                value: rows.len().to_string(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::Text(vec![TextRunBlock {
                            kind: TextKind::Code {
                                language: "SQL".into(),
                                caption: None,
                            },
                            content: query_sql.clone(),
                        }]),
                        Brick::ListView(vm),
                    ]),
                    actions: vec![
                        PanelAction::new("list.open", "Inspect").shortcut("⏎").tone(Tone::Strong),
                        PanelAction::new("list.filter", "Filter").shortcut("/"),
                        PanelAction::new("width.narrow", "Narrower").shortcut("-"),
                        PanelAction::new("width.widen", "Wider").shortcut("+"),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: format!("query_{}", table_name),
                        sql: query_sql,
                        rows_returned: rows.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::SqlRowInspector {
                table_name,
                row_index,
            } => {
                let tbl = store.sql_tables.iter().find(|t| t.name == *table_name);
                let mut entries = Vec::new();
                let mut schema = String::new();
                if let Some(t) = tbl {
                    schema = t.schema_sql.clone();
                    if let Some(row) = t.rows.get(*row_index) {
                        for (col, val) in t.columns.iter().zip(row.iter()) {
                            entries.push(MetaEntry {
                                key: col.to_uppercase(),
                                value: val.clone(),
                                link: None,
                            });
                        }
                    }
                }
                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Row".into(),
                    eyebrow: "ROW".into(),
                    title: format!("{} #{}", table_name, row_index + 1),
                    about: format!("Record #{} from {}", row_index + 1, table_name),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some(table_name.to_uppercase()),
                            title: format!("row #{}", row_index + 1),
                            stats: Vec::new(),
                        },
                        Brick::Meta(entries),
                        Brick::Text(vec![TextRunBlock {
                            kind: TextKind::Code {
                                language: "SQL".into(),
                                caption: Some("SCHEMA".into()),
                            },
                            content: schema,
                        }]),
                    ]),
                    actions: Vec::new(),
                    sql_queries: vec![SqlQuery {
                        name: "inspect_row".into(),
                        sql: format!("SELECT * FROM {} LIMIT 1 OFFSET {};", table_name, row_index),
                        rows_returned: 1,
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::AgentSessions { list } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Agents".into(),
                    eyebrow: "AGENTS".into(),
                    title: "agents".into(),
                    about: "Context-aware sessions".into(),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("AGENTS".into()),
                            title: "agents".into(),
                            stats: vec![InlineStat {
                                label: "sessions".into(),
                                value: rows.len().to_string(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::ListView(vm),
                    ]),
                    actions: vec![
                        PanelAction::new("list.open", "Open").shortcut("⏎").tone(Tone::Strong),
                        PanelAction::new("list.filter", "Filter").shortcut("/"),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "list_sessions".into(),
                        sql: "SELECT id, title, model, status FROM agent_sessions;".into(),
                        rows_returned: rows.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::AgentConversation { session_id } => {
                let Some(s) = store.agent_sessions.iter().find(|s| s.id == *session_id) else {
                    return empty_panel_view(self, "Session not found");
                };
                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Agent".into(),
                    eyebrow: "AGENT".into(),
                    title: s.title.clone(),
                    about: s.summary.clone(),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some(s.model.to_uppercase()),
                            title: s.title.clone(),
                            stats: vec![InlineStat {
                                label: "status".into(),
                                value: s.status.clone(),
                                tone: Tone::Neutral,
                            }],
                        },
                        Brick::Meta(vec![MetaEntry {
                            key: "CONTEXT".into(),
                            value: s.attached_context.clone(),
                            link: None,
                        }]),
                        Brick::Feed(s.turns.clone()),
                    ]),
                    actions: vec![
                        PanelAction::new("agent.ask_followup", "Run Audit")
                            .shortcut("r")
                            .preview_shortcut("⇧R")
                            .tone(Tone::Strong),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "load_turns".into(),
                        sql: format!("SELECT author, body FROM agent_turns WHERE session_id = '{}';", s.id),
                        rows_returned: s.turns.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::EffectsLog { list } => {
                let (rows, tags) = self.list_source(store, effects).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                let total = effects.records().len();
                let failed = effects.failed_count();

                let mut stats = vec![InlineStat {
                    label: "recorded".into(),
                    value: total.to_string(),
                    tone: Tone::Neutral,
                }];
                if failed > 0 {
                    stats.push(InlineStat {
                        label: "failed".into(),
                        value: failed.to_string(),
                        tone: Tone::Alert,
                    });
                }

                let mut actions = vec![
                    PanelAction::new("list.open", "Inspect").shortcut("⏎").tone(Tone::Strong),
                    PanelAction::new("list.filter", "Filter").shortcut("/"),
                ];
                if failed > 0 {
                    actions.push(
                        PanelAction::new("effects.retry_failed", format!("Retry Failed ({})", failed))
                            .shortcut("r")
                            .tone(Tone::Alert),
                    );
                }
                actions.push(PanelAction::new("effects.simulate_error", "Test Error").shortcut("x"));

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Effects".into(),
                    eyebrow: "SYSTEM".into(),
                    title: "effects".into(),
                    about: format!("Isolated side-effect log ({} recorded, {} failed)", total, failed),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Brick::Header {
                            eyebrow: Some("SYSTEM".into()),
                            title: "effects".into(),
                            stats,
                        },
                        Brick::ListView(vm),
                    ]),
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "list_effects".into(),
                        sql: "SELECT id, kind, category, status, summary FROM system_effects ORDER BY id DESC;".into(),
                        rows_returned: total,
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::EffectDetail { effect_id } => {
                let Some(rec) = effects.record_by_id(*effect_id) else {
                    return empty_panel_view(self, "Effect not found");
                };
                let failed_msg = match &rec.status {
                    EffectStatus::Applied => None,
                    EffectStatus::Failed(err) => Some(err.clone()),
                };
                let mut bricks = vec![
                    Brick::Header {
                        eyebrow: Some(rec.category.to_uppercase()),
                        title: format!("effect #{}", rec.id),
                        stats: vec![InlineStat {
                            label: "status".into(),
                            value: rec.status.badge_label().into(),
                            tone: if failed_msg.is_some() {
                                Tone::Alert
                            } else {
                                Tone::Neutral
                            },
                        }],
                    },
                    Brick::Meta(vec![
                        MetaEntry {
                            key: "KIND".into(),
                            value: rec.kind.clone(),
                            link: None,
                        },
                        MetaEntry {
                            key: "SUMMARY".into(),
                            value: rec.summary.clone(),
                            link: None,
                        },
                    ]),
                ];
                if let Some(err) = &failed_msg {
                    bricks.push(Brick::Text(vec![TextRunBlock {
                        kind: TextKind::Callout(Tone::Alert),
                        content: err.clone(),
                    }]));
                }
                bricks.push(Brick::Text(vec![TextRunBlock {
                    kind: TextKind::Code {
                        language: "EFFECT".into(),
                        caption: Some("PAYLOAD".into()),
                    },
                    content: rec.effect.payload_text(),
                }]));

                let mut actions = vec![
                    PanelAction::new("effect.copy_payload", "Copy Payload")
                        .shortcut("c")
                        .preview_shortcut("⇧C"),
                ];
                if failed_msg.is_some() {
                    actions.insert(
                        0,
                        PanelAction::new("effect.retry", "Retry Effect")
                            .shortcut("r")
                            .preview_shortcut("⇧R")
                            .tone(Tone::Alert),
                    );
                } else {
                    actions.insert(
                        0,
                        PanelAction::new("effect.retry", "Replay Effect")
                            .shortcut("r")
                            .preview_shortcut("⇧R")
                            .tone(Tone::Strong),
                    );
                }

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Effect".into(),
                    eyebrow: "EFFECT".into(),
                    title: format!("effect #{}", rec.id),
                    about: rec.summary.clone(),
                    max_width: self.max_width,
                    document: UiDocument::new(bricks),
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "inspect_effect".into(),
                        sql: format!("SELECT * FROM system_effects WHERE id = {};", rec.id),
                        rows_returned: 1,
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
        };

        // Ensure every ListView panel exposes `Clear (N)` (`Esc`) in the action bar whenever rows are marked.
        if let Some(marked) = view.document.bricks.iter().find_map(|b| match b {
            Brick::ListView(vm) => Some(vm.marked_count),
            _ => None,
        }) && marked > 0
            && !view.actions.iter().any(|a| a.id == "list.clear_marks")
        {
            view.actions.push(
                PanelAction::new("list.clear_marks", format!("Clear ({})", marked)).shortcut("Esc"),
            );
        }

        view
    }
}

fn empty_panel_view(panel: &PanelInstance, title: &str) -> PanelView {
    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "Empty".into(),
        eyebrow: "PANEL".into(),
        title: title.into(),
        about: title.into(),
        max_width: panel.max_width,
        document: UiDocument::default(),
        actions: Vec::new(),
        sql_queries: Vec::new(),
        supports_local_undo: false,
        is_editable: false,
    }
}
