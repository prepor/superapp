//! Prototype applications built exclusively in the Superapp v2 Universal UI Language.
//!
//! Every collection across Mail, Files, Contacts, Notes, Backlinks, Tasks, SQL,
//! and Agents reuses the single universal `ListState` / `Block::ListView` building
//! block for search, `@tag` filtering + autocomplete, multi-selection marks,
//! batch actions, and live preview.

use crate::listview::{FilterTagDef, ListRow, ListState};
use crate::panel::{LocalUndoStack, PanelAction, PanelId, PanelKey, PanelView, PanelWidth, SqlQuery};
use crate::ui::{
    Block, CheckItem, MetaEntry, NavTarget, ProseKind, ProseParagraph, StatItem, TableRow,
    TimelineEntry, Tone, UiDocument,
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

#[derive(Clone, Debug)]
pub struct MilestoneData {
    pub id: String,
    pub title: String,
    pub phase: String,
    pub owner: String,
    pub summary: String,
    pub initial_tasks: Vec<CheckItem>,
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
    pub turns: Vec<TimelineEntry>,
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
                        body: "Removing actions from inside panels into a shared footer transforms the silhouette. Panels stop feeling like tiny browser windows and start reading like architectural pages.\n\nKeep the display headings oversized and light—let type carry hierarchy instead of 1pt boxes.".into(),
                    },
                    MailMessage {
                        id: "m2".into(),
                        sender: "You".into(),
                        role: "Author".into(),
                        timestamp: "Today, 16:05".into(),
                        body: "Agreed. And making Preview actions live right alongside Focused actions in the footer means you can triage an entire inbox with one hand without shifting focus once.".into(),
                    },
                    MailMessage {
                        id: "m3".into(),
                        sender: "Elena Rostova".into(),
                        role: "Design Partner".into(),
                        timestamp: "Today, 16:42".into(),
                        body: "Exactly. Also check the 1/3 right sidebar behavior: when the sidebar slides open, a 4-unit list + 6-unit preview should compress gracefully so neither clips off-screen.".into(),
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
                    body: "GPUI's TextLayout exposes exact byte-index hit testing across wrapped lines via index_for_position(). Pairing that with StyledText highlights gives native multi-line text selection everywhere by default.\n\nNext milestone: wire the same core IR directly to our Android touch renderer.".into(),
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
                    body: "Enforcing at most one parent and one child per panel removes 80% of spatial bookkeeping. Because any panel can be detached with its child chain into the Locus sidebar or a brand-new Locus, nothing is ever lost—and the mental model translates 1:1 to a phone screen.".into(),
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
                    body: "Every panel already knows the exact SQL queries that populated its rows. Recording those queries in Panel Context makes debugging and agent handoff effortless—one Cmd+I copies identity, parent/child graph, SQL queries, and available actions.".into(),
                }],
            },
            MailThreadData {
                id: "thr-105".into(),
                subject: "Weekly digest: Touch ergonomics in Overview mode".into(),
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
                    body: "Overview mode drag-and-drop bridges desktop and touch cleanly. Dragging a child node out of a chain visually shows '+ N children' moving along while detaching from its former parent.".into(),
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
                size: "2 dirs".into(),
                modified: "Today 17:15".into(),
                modified_recently: true,
                summary: "Core kernel and GPUI desktop renderer crates".into(),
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
                modified: "Today 17:09".into(),
                modified_recently: true,
                summary: "v2 design specification and architectural notes".into(),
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
                modified: "Today 17:11".into(),
                modified_recently: true,
                summary: "Workspace manifest for superapp-core and superapp-desktop".into(),
                preview_content: "[workspace]\nresolver = \"2\"\nmembers = [\n    \"crates/core\",\n    \"crates/desktop\",\n]\n".into(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/README.md".into(),
                parent_dir: "/superapp".into(),
                name: "README.md".into(),
                is_dir: false,
                ext: Some("md".into()),
                size: "1.6 KB".into(),
                modified: "Today 17:10".into(),
                modified_recently: false,
                summary: "Superapp v2 overview and run commands".into(),
                preview_content: "# superapp v2\n\nA keyboard-first, touch-ready personal operating environment built on a universal UI language and rendered natively with GPUI.\n".into(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/crates/listview.rs".into(),
                parent_dir: "/superapp/crates".into(),
                name: "listview.rs".into(),
                is_dir: false,
                ext: Some("rs".into()),
                size: "14.2 KB".into(),
                modified: "Just now".into(),
                modified_recently: true,
                summary: "Reusable ListView search, @tag filter, marks, and preview engine".into(),
                preview_content: "pub struct ListState {\n    pub filter_text: String,\n    pub cursor_key: Option<String>,\n    pub marks: BTreeSet<String>,\n}\n".into(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/crates/layout.rs".into(),
                parent_dir: "/superapp/crates".into(),
                name: "layout.rs".into(),
                is_dir: false,
                ext: Some("rs".into()),
                size: "4.9 KB".into(),
                modified: "Today 17:16".into(),
                modified_recently: true,
                summary: "12-unit responsive width math & focus+preview visibility guarantee".into(),
                preview_content: "pub fn compute_stage_layout(\n    viewport_width: f32,\n    sidebar_open: bool,\n    panel_widths: &[PanelWidth],\n    focused_index: usize,\n    preview_index: Option<usize>,\n) -> StageLayout".into(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/crates/shell.rs".into(),
                parent_dir: "/superapp/crates".into(),
                name: "shell.rs".into(),
                is_dir: false,
                ext: Some("rs".into()),
                size: "24.8 KB".into(),
                modified: "Today 17:28".into(),
                modified_recently: true,
                summary: "GPUI desktop shell, shared footer, and right 1/3 sidebar".into(),
                preview_content: "impl Render for SuperappShell {\n    // Top Locus pivot bar + horizontal stage + right 1/3 sidebar + shared footer\n}".into(),
                deleted: false,
            },
            FileEntryData {
                path: "/superapp/docs/DESIGN.md".into(),
                parent_dir: "/superapp/docs".into(),
                name: "DESIGN.md".into(),
                is_dir: false,
                ext: Some("md".into()),
                size: "6.4 KB".into(),
                modified: "Just now".into(),
                modified_recently: true,
                summary: "Complete Superapp v2 specification".into(),
                preview_content: "# Superapp v2 — Design Specification\n\n- Universal UI Language & Reusable ListView\n- Locus with single linear hierarchy & right 1/3 Sidebar\n- Shared Footer for Focused + Preview Actions\n".into(),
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
                notes: "Focusing on typographic hierarchy, calm monochrome contrast, and mobile/desktop spatial continuity for v2.".into(),
                primary_thread_id: Some("thr-101".into()),
            },
            ContactData {
                id: "ct-marcus".into(),
                name: "Marcus Chen".into(),
                role: "Systems Engineer · GPU & Layout".into(),
                email: "mchen@systems.dev".into(),
                location: "Seattle".into(),
                notes: "Working on GPUI text shaping, zero-copy layout passes, and frame scheduling.".into(),
                primary_thread_id: Some("thr-102".into()),
            },
            ContactData {
                id: "ct-soren".into(),
                name: "Soren Lindqvist".into(),
                role: "Product Architecture Advisor".into(),
                email: "soren@nordic.io".into(),
                location: "Stockholm".into(),
                notes: "Advocate for strict linear panel chains and keyboard/touch parity.".into(),
                primary_thread_id: Some("thr-103".into()),
            },
            ContactData {
                id: "ct-nadia".into(),
                name: "Nadia Okafor".into(),
                role: "Database & Sync Lead".into(),
                email: "nadia@localfirst.org".into(),
                location: "London".into(),
                notes: "Designing reactive SQLite queries and deterministic Panel Context snapshots.".into(),
                primary_thread_id: Some("thr-104".into()),
            },
            ContactData {
                id: "ct-hanna".into(),
                name: "Hanna Berg".into(),
                role: "Mobile Interaction Designer".into(),
                email: "hanna@mobilecraft.co".into(),
                location: "Berlin".into(),
                notes: "Validating gesture equivalence for Overview drag-and-drop and bottom footer taps.".into(),
                primary_thread_id: Some("thr-105".into()),
            },
        ];

        let notes = vec![
            NoteMeta {
                id: "note-manifesto".into(),
                title: "Superapp v2 Manifesto".into(),
                updated: "Edited 4m ago".into(),
                tags: vec!["core".into(), "ui-language".into(), "spec".into()],
                initial_body: "1. Build one universal UI language small enough to memorize, rich enough to express every app.\n\n2. Make ListView a fundamental reusable primitive with search, @tag filtering, multi-selection marks, hidden marks band, and automatic live preview.\n\n3. Replace freeform grids with Loci: one active linear chain (parent -> child) plus an optional right-side hierarchy sidebar.\n\n4. Move actions out of panels into a shared footer that surfaces Focused actions, Preview actions, Global records, and Notifications.\n\n5. Drop cross-app undo. Cmd+Z belongs solely to the focused panel; workspace movement belongs to dedicated Navigational History.\n\n(Click this editor to type directly, then test Cmd+Z / Cmd+Shift+Z for panel-local undo!)".into(),
                backlinks: vec![
                    ("v2 UI Language & Windows Phone typography".into(), "mail.thread".into(), "thr-101".into()),
                    ("Phase 1: GPUI Desktop Prototype".into(), "tasks.milestone".into(), "ms-proto".into()),
                    ("Layout Engine Audit".into(), "agent.session".into(), "ag-layout".into()),
                ],
            },
            NoteMeta {
                id: "note-typography".into(),
                title: "Typography as Chrome".into(),
                updated: "Edited 2h ago".into(),
                tags: vec!["visual".into(), "metro".into()],
                initial_body: "Windows Phone proved that big, clean display typography creates spatial orientation better than heavy boxes and thick borders.\n\n- Oversized light/regular headings anchor each panel.\n- Quiet tracked eyebrows identify kind and hierarchy depth.\n- Monochrome surfaces keep reading calm; color accents appear only when signaling focus, preview, active status, or danger.\n- Every word is selectable by default.".into(),
                backlinks: vec![(
                    "v2 UI Language & Windows Phone typography".into(),
                    "mail.thread".into(),
                    "thr-101".into(),
                )],
            },
            NoteMeta {
                id: "note-mobile".into(),
                title: "Desktop <-> Android Parity".into(),
                updated: "Edited yesterday".into(),
                tags: vec!["mobile".into(), "touch".into()],
                initial_body: "Every interaction in v2 has both a zero-latency keyboard chord and an effortless touch gesture:\n\n- Linear chain = horizontal swipe strip on mobile.\n- Shared footer = thumb-zone action dock on mobile.\n- Overview drag-and-drop = direct long-press & drag across Loci and sidebars.\n- Right 1/3 sidebar on desktop = slide-over hierarchy drawer on phone.".into(),
                backlinks: vec![(
                    "Weekly digest: Touch ergonomics in Overview mode".into(),
                    "mail.thread".into(),
                    "thr-105".into(),
                )],
            },
        ];

        let milestones = vec![
            MilestoneData {
                id: "ms-proto".into(),
                title: "Phase 1: GPUI Desktop Prototype".into(),
                phase: "In Progress".into(),
                owner: "Core Shell".into(),
                summary: "Validate the Locus model, reusable ListView, linear hierarchy, preview dual-visibility, shared footer actions, selectable text, local undo, nav history, and overview drag-and-drop in native GPUI.".into(),
                initial_tasks: vec![
                    CheckItem {
                        id: "t1".into(),
                        label: "Linear parent -> child Locus model".into(),
                        detail: Some("Max 1 parent, max 1 child; subtree detach severs parent".into()),
                        checked: true,
                        tag: Some(("Kernel".into(), Tone::Positive)),
                    },
                    CheckItem {
                        id: "t2".into(),
                        label: "Reusable ListView (search, @tags, marks, preview)".into(),
                        detail: Some("Shared across Mail, Files, Notes, Contacts, Roadmap, SQL, Agents".into()),
                        checked: true,
                        tag: Some(("ListView".into(), Tone::Positive)),
                    },
                    CheckItem {
                        id: "t3".into(),
                        label: "12-unit responsive layout + 1/3 right sidebar".into(),
                        detail: Some("Min 4u; focused & preview both 100% on screen".into()),
                        checked: true,
                        tag: Some(("Layout".into(), Tone::Positive)),
                    },
                    CheckItem {
                        id: "t4".into(),
                        label: "Shared footer for Focused + Preview + Batch actions".into(),
                        detail: Some("Plus global records and integrated notifications".into()),
                        checked: true,
                        tag: Some(("Shell".into(), Tone::Primary)),
                    },
                    CheckItem {
                        id: "t5".into(),
                        label: "Android touch target using same core IR".into(),
                        detail: Some("Scheduled for Phase 2 after desktop iteration".into()),
                        checked: false,
                        tag: Some(("Mobile".into(), Tone::Neutral)),
                    },
                ],
            },
            MilestoneData {
                id: "ms-lang".into(),
                title: "Universal UI Language Grammar".into(),
                phase: "Review".into(),
                owner: "UI Spec".into(),
                summary: "Refine the minimal block grammar so Mail, Files, Notes, Tasks, SQL Explorer, and Agents all render cleanly without app-specific chrome.".into(),
                initial_tasks: vec![
                    CheckItem {
                        id: "l1".into(),
                        label: "Hero, StatStrip, MetaGrid, Prose primitives".into(),
                        detail: Some("Typography-first hierarchy with default text selection".into()),
                        checked: true,
                        tag: Some(("Done".into(), Tone::Positive)),
                    },
                    CheckItem {
                        id: "l2".into(),
                        label: "Universal ListView with hidden-marks band & autocomplete".into(),
                        detail: Some("Single core engine + single GPUI widget reused everywhere".into()),
                        checked: true,
                        tag: Some(("Done".into(), Tone::Positive)),
                    },
                    CheckItem {
                        id: "l3".into(),
                        label: "Streaming attachment & media primitives".into(),
                        detail: Some("Inline audio/image/PDF cards for future iterations".into()),
                        checked: false,
                        tag: Some(("Next".into(), Tone::Neutral)),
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
                    vec!["thr-105".into(), "Hanna Berg".into(), "Weekly digest: Touch ergonomics in Overview mode".into(), "unread".into(), "Mon".into()],
                ],
            },
            SqlTableData {
                name: "loci_state".into(),
                row_count: 3,
                size_label: "12 KB".into(),
                description: "Persistent Locus hierarchy snapshots and sidebar order.".into(),
                schema_sql: "CREATE TABLE loci_state (\n  locus_id INTEGER PRIMARY KEY,\n  name TEXT NOT NULL,\n  active_hierarchy_id INTEGER NOT NULL,\n  sidebar_open INTEGER NOT NULL\n);".into(),
                columns: vec!["locus".into(), "name".into(), "chains".into(), "sidebar".into(), "mode".into()],
                rows: vec![
                    vec!["L1".into(), "Comms".into(), "3 hierarchies".into(), "optional (1/3)".into(), "Focus + Preview".into()],
                    vec!["L2".into(), "Notes & Spec".into(), "2 hierarchies".into(), "optional (1/3)".into(), "Local Undo".into()],
                    vec!["L3".into(), "Workspace & Data".into(), "3 hierarchies".into(), "optional (1/3)".into(), "Files + SQL".into()],
                ],
            },
            SqlTableData {
                name: "nav_history".into(),
                row_count: 14,
                size_label: "8 KB".into(),
                description: "Dedicated navigational trail for panel open/close/focus hops.".into(),
                schema_sql: "CREATE TABLE nav_history (\n  seq INTEGER PRIMARY KEY,\n  event_kind TEXT NOT NULL,\n  locus_id INTEGER NOT NULL,\n  panel_key TEXT NOT NULL,\n  recorded_at TEXT NOT NULL\n);".into(),
                columns: vec!["seq".into(), "event".into(), "panel_key".into(), "locus".into(), "note".into()],
                rows: vec![
                    vec!["#01".into(), "Boot".into(), "mail.inbox(primary)".into(), "Comms".into(), "Initial stage".into()],
                    vec!["#02".into(), "Previewed".into(), "mail.thread(thr-101)".into(), "Comms".into(), "Focus stayed on Inbox".into()],
                    vec!["#03".into(), "Switched".into(), "notes.doc(note-manifesto)".into(), "Notes & Spec".into(), "Local undo enabled".into()],
                ],
            },
        ];

        let agent_sessions = vec![
            AgentSessionData {
                id: "ag-layout".into(),
                title: "Layout Engine Audit".into(),
                model: "Claude".into(),
                status: "Ready".into(),
                summary: "Verified 12-unit width clamping, right 1/3 sidebar adaptation, and focus+preview co-visibility bounds.".into(),
                attached_context: "mail.inbox(primary) -> mail.thread(thr-101) [preview]".into(),
                turns: vec![
                    TimelineEntry {
                        id: "at1".into(),
                        author: "You".into(),
                        role: Some("Attached Context: mail.inbox(primary)".into()),
                        timestamp: "16:20".into(),
                        body: "Check whether a 6u focused panel + 6u preview panel can both remain 100% visible when the 1/3 right sidebar is open on a 1440px viewport.".into(),
                        tone: Tone::Neutral,
                    },
                    TimelineEntry {
                        id: "at2".into(),
                        author: "Shell Auditor".into(),
                        role: Some("Agent · 2 SQL queries inspected".into()),
                        timestamp: "16:21".into(),
                        body: "Confirmed: with the 1/3 right sidebar occupying 480px, the remaining stage is 960px (usable 924px). Both focused and preview panels scale proportionally to 455px each + 14px gap, keeping 100% of both panels inside the viewport without clipping.".into(),
                        tone: Tone::Primary,
                    },
                ],
            },
            AgentSessionData {
                id: "ag-triage".into(),
                title: "Inbox Summary Draft".into(),
                model: "Gemini".into(),
                status: "Idle".into(),
                summary: "Synthesizes unread design and engineering threads into a concise briefing.".into(),
                attached_context: "mail.thread(thr-101), mail.thread(thr-102)".into(),
                turns: vec![TimelineEntry {
                    id: "at3".into(),
                    author: "Local Assistant".into(),
                    role: Some("3 unread threads scanned".into()),
                    timestamp: "16:45".into(),
                    body: "Three unread items require attention:\n1. Elena highlighted keeping display typography oversized while moving actions to the footer.\n2. Marcus confirmed GPUI TextLayout supports wrapped multi-line default selection.\n3. Hanna shared touch ergonomics notes for Overview drag-and-drop.".into(),
                    tone: Tone::Positive,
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

/// Catalog entry for the Launcher.
#[derive(Clone, Debug)]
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
            subtitle: "Reusable ListView with @unread/@from filters, marks & preview".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("files.dir", "/superapp"),
            title: "Files (/superapp)".into(),
            kind_label: "Files".into(),
            subtitle: "Reusable ListView directory browser with @dir/@ext filters & preview".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("contacts.list", "all"),
            title: "Contacts".into(),
            kind_label: "People".into(),
            subtitle: "Directory with @loc/@role filtering & batch compose".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("notes.index", "all"),
            title: "Notes".into(),
            kind_label: "Notes".into(),
            subtitle: "Notes index with @tag filter & local-undo editor preview".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("tasks.roadmap", "v2"),
            title: "Roadmap".into(),
            kind_label: "Tasks".into(),
            subtitle: "Milestones & interactive checklists with local undo".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("sql.tables", "local"),
            title: "SQL Explorer".into(),
            kind_label: "Data".into(),
            subtitle: "Inspect local tables, queries, and row records".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("agent.sessions", "all"),
            title: "Agents".into(),
            kind_label: "Agent".into(),
            subtitle: "Context-aware assistant sessions".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("mail.draft", "new"),
            title: "New Email Draft".into(),
            kind_label: "Compose".into(),
            subtitle: "Compose message with local panel undo/redo".into(),
            default_width: PanelWidth::new(6),
        },
    ];

    for t in &store.threads {
        if !t.archived {
            items.push(LaunchTemplate {
                key: PanelKey::new("mail.thread", &t.id),
                title: t.subject.clone(),
                kind_label: "Thread".into(),
                subtitle: format!("From {} · {}", t.from_name, t.time),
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
            default_width: PanelWidth::new(8),
        });
    }
    items
}

#[derive(Clone, Debug)]
pub enum PanelState {
    MailInbox {
        list: ListState,
    },
    MailThread {
        thread_id: String,
    },
    MailDraft {
        to: String,
        subject: String,
        body: LocalUndoStack<String>,
        sent: bool,
    },
    FilesDir {
        dir_path: String,
        list: ListState,
    },
    FileCard {
        file_path: String,
    },
    ContactsList {
        list: ListState,
    },
    ContactCard {
        contact_id: String,
    },
    NotesIndex {
        list: ListState,
    },
    NoteEditor {
        note_id: String,
        title: String,
        body: LocalUndoStack<String>,
        saved_body: String,
    },
    NoteBacklinks {
        note_id: String,
        list: ListState,
    },
    RoadmapIndex {
        list: ListState,
    },
    MilestoneDetail {
        milestone_id: String,
        selected: usize,
        tasks: LocalUndoStack<Vec<CheckItem>>,
    },
    SqlTables {
        list: ListState,
    },
    SqlQueryView {
        table_name: String,
        selected_row: usize,
    },
    SqlRowInspector {
        table_name: String,
        row_index: usize,
    },
    AgentSessions {
        list: ListState,
    },
    AgentConversation {
        session_id: String,
    },
}

#[derive(Clone, Debug)]
pub struct PanelInstance {
    pub id: PanelId,
    pub key: PanelKey,
    pub max_width: PanelWidth,
    pub state: PanelState,
}

#[derive(Clone, Debug)]
pub enum ActionEffect {
    None,
    Notify(String, Tone),
    OpenChild { target: NavTarget, preview: bool },
    CloseSelf,
}

impl PanelInstance {
    pub fn from_key(id: PanelId, key: PanelKey, store: &DemoStore) -> Self {
        let (max_width, state) = match key.kind.as_str() {
            "mail.inbox" => (
                PanelWidth::new(5),
                PanelState::MailInbox {
                    list: ListState::new("inbox-list", "Filter mail... try @unread, @from:elena, @starred"),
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
                            "Hi {},\n\nThanks for the notes — iterating on the v2 GPUI prototype now.\n",
                            t.from_name.split_whitespace().next().unwrap_or("there")
                        ),
                    )
                } else if key.arg.starts_with("group:") {
                    (
                        key.arg.trim_start_matches("group:").to_string(),
                        "Superapp v2 — Group Update".into(),
                        "Sharing the latest progress across the team.\n".into(),
                    )
                } else {
                    (
                        "elena@atelier.studio".into(),
                        "Superapp v2 — Design Review".into(),
                        "Sharing the latest notes on Locus hierarchies and typography.\n".into(),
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
                        list: ListState::new(
                            format!("files-{}", dir_path),
                            "Filter files... try @dir, @ext:rs, @recent",
                        ),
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
                    list: ListState::new("contacts-list", "Filter people... try @loc:zurich, @role:design"),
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
                    list: ListState::new("notes-list", "Filter notes... try @tag:core, @tag:mobile"),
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
                    None => (key.arg.clone(), "Untitled Note".into(), String::new()),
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
                    list: ListState::new("backlinks-list", "Filter links... try @kind:mail"),
                },
            ),
            "tasks.roadmap" => (
                PanelWidth::new(5),
                PanelState::RoadmapIndex {
                    list: ListState::new("roadmap-list", "Filter milestones... try @phase:progress"),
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
                        selected: 0,
                        tasks: LocalUndoStack::new(tasks),
                    },
                )
            }
            "sql.tables" => (
                PanelWidth::new(4),
                PanelState::SqlTables {
                    list: ListState::new("sql-tables", "Filter tables..."),
                },
            ),
            "sql.query" => (
                PanelWidth::new(8),
                PanelState::SqlQueryView {
                    table_name: key.arg.clone(),
                    selected_row: 0,
                },
            ),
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
                    list: ListState::new("agent-sessions", "Filter sessions... try @status:ready"),
                },
            ),
            "agent.session" => (
                PanelWidth::new(7),
                PanelState::AgentConversation {
                    session_id: key.arg.clone(),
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
    // Unified Reusable ListView Interface (one path for ALL list panels!)
    // -------------------------------------------------------------------------

    pub fn list_state(&self) -> Option<&ListState> {
        match &self.state {
            PanelState::MailInbox { list }
            | PanelState::FilesDir { list, .. }
            | PanelState::ContactsList { list }
            | PanelState::NotesIndex { list }
            | PanelState::NoteBacklinks { list, .. }
            | PanelState::RoadmapIndex { list }
            | PanelState::SqlTables { list }
            | PanelState::AgentSessions { list } => Some(list),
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
            | PanelState::SqlTables { list }
            | PanelState::AgentSessions { list } => Some(list),
            _ => None,
        }
    }

    pub fn list_source(&self, store: &DemoStore) -> Option<(Vec<ListRow>, Vec<FilterTagDef>)> {
        match &self.state {
            PanelState::MailInbox { .. } => {
                let rows = store
                    .threads
                    .iter()
                    .filter(|t| !t.archived)
                    .map(|t| {
                        let snippet = t
                            .messages
                            .last()
                            .map(|m| m.body.as_str())
                            .unwrap_or("");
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
                            row = row
                                .badge(tag, Tone::Neutral)
                                .with_field_tag("tag", tag);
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
                    FilterTagDef::boolean("unread", "Unread mail threads"),
                    FilterTagDef::boolean("starred", "Starred threads"),
                    FilterTagDef::valued("from", "Filter by sender", senders),
                    FilterTagDef::valued(
                        "tag",
                        "Filter by category tag",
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
                            row = row.badge("DIR", Tone::Primary);
                        } else if let Some(ext) = &f.ext {
                            row = row
                                .badge(ext.to_uppercase(), Tone::Neutral)
                                .with_field_tag("ext", ext);
                        }
                        row
                    })
                    .collect();

                let tags = vec![
                    FilterTagDef::boolean("dir", "Folders only"),
                    FilterTagDef::boolean("recent", "Modified recently"),
                    FilterTagDef::valued(
                        "ext",
                        "File extension",
                        vec!["rs".into(), "md".into(), "toml".into()],
                    ),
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
                    FilterTagDef::valued("loc", "City / location", locs),
                    FilterTagDef::valued(
                        "role",
                        "Role keyword",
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
                    FilterTagDef::boolean("linked", "Notes with backlinks"),
                    FilterTagDef::valued(
                        "tag",
                        "Note tag",
                        vec!["core".into(), "ui-language".into(), "visual".into(), "mobile".into()],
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
                            .badge(group.to_uppercase(), Tone::Primary)
                            .target(NavTarget::new(kind, arg, title))
                            .with_field_tag("kind", &group)
                    })
                    .collect();
                let tags = vec![FilterTagDef::valued(
                    "kind",
                    "Source panel app",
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
                            .badge(&m.phase, Tone::Primary)
                            .target(NavTarget::new("tasks.milestone", &m.id, &m.title))
                            .with_field_tag("phase", &m.phase)
                            .with_field_tag("owner", &m.owner)
                    })
                    .collect();
                let tags = vec![
                    FilterTagDef::valued(
                        "phase",
                        "Milestone status",
                        vec!["In Progress".into(), "Review".into()],
                    ),
                    FilterTagDef::valued(
                        "owner",
                        "Owner area",
                        vec!["Core Shell".into(), "UI Spec".into()],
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
                            .target(NavTarget::new(
                                "sql.query",
                                &t.name,
                                format!("SELECT * FROM {}", t.name),
                            ))
                            .search_blob(&t.schema_sql)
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
                            .badge(&s.status, Tone::Positive)
                            .target(NavTarget::new("agent.session", &s.id, &s.title))
                            .search_blob(&s.attached_context)
                            .with_field_tag("status", &s.status)
                            .with_field_tag("model", &s.model)
                    })
                    .collect();
                let tags = vec![
                    FilterTagDef::valued("status", "Session state", vec!["Ready".into(), "Idle".into()]),
                    FilterTagDef::valued("model", "Model family", vec!["Claude".into(), "Gemini".into()]),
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
                    Err(format!("Nothing left to undo in \"{}\"", title))
                }
            }
            PanelState::MailDraft { body, subject, .. } => {
                if body.undo() {
                    Ok(format!("Undid edit in draft \"{}\"", subject))
                } else {
                    Err("Draft is already at its initial state".into())
                }
            }
            PanelState::MilestoneDetail { tasks, .. } => {
                if tasks.undo() {
                    Ok("Undid checklist change".into())
                } else {
                    Err("No checklist edits to undo".into())
                }
            }
            _ => Err("This panel has no local undo — use Cmd+[ / Cmd+] for navigation history".into()),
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
                    Ok(format!("Redid edit in draft \"{}\"", subject))
                } else {
                    Err("Nothing to redo in draft".into())
                }
            }
            PanelState::MilestoneDetail { tasks, .. } => {
                if tasks.redo() {
                    Ok("Redid checklist change".into())
                } else {
                    Err("No checklist edits to redo".into())
                }
            }
            _ => Err("This panel has no local redo — use Cmd+] for forward history".into()),
        }
    }

    /// Moves cursor by `delta` rows (supporting Shift+Arrow range marking for ListView)
    /// and returns the target for automatic live Preview!
    pub fn move_selection(
        &mut self,
        delta: isize,
        extend_marks: bool,
        store: &DemoStore,
    ) -> Option<NavTarget> {
        if let Some((rows, tags)) = self.list_source(store) {
            return self
                .list_state_mut()
                .and_then(|ls| ls.step_cursor(delta, extend_marks, &rows, &tags));
        }

        match &mut self.state {
            PanelState::MilestoneDetail {
                selected, tasks, ..
            } => {
                let len = tasks.current().len();
                if len > 0 {
                    *selected = step_index(*selected, delta, len);
                }
                None
            }
            PanelState::SqlQueryView {
                table_name,
                selected_row,
            } => {
                let tbl = store.sql_tables.iter().find(|t| t.name == *table_name)?;
                if tbl.rows.is_empty() {
                    return None;
                }
                *selected_row = step_index(*selected_row, delta, tbl.rows.len());
                Some(NavTarget::new(
                    "sql.row",
                    format!("{}:{}", tbl.name, *selected_row),
                    format!("Row #{}", *selected_row + 1),
                ))
            }
            _ => None,
        }
    }

    pub fn select_list_key(
        &mut self,
        row_key: &str,
        shift_range: bool,
        store: &DemoStore,
    ) -> Option<NavTarget> {
        if let Some((rows, tags)) = self.list_source(store) {
            return self
                .list_state_mut()
                .and_then(|ls| ls.select_by_key(row_key, shift_range, &rows, &tags));
        }
        None
    }

    pub fn select_non_list_row(&mut self, index: usize, store: &DemoStore) -> Option<NavTarget> {
        match &mut self.state {
            PanelState::MilestoneDetail {
                selected, tasks, ..
            } => {
                if index < tasks.current().len() {
                    *selected = index;
                    let mut next = tasks.current().clone();
                    next[index].checked = !next[index].checked;
                    tasks.commit(next);
                }
                None
            }
            PanelState::SqlQueryView {
                table_name,
                selected_row,
            } => {
                let tbl = store.sql_tables.iter().find(|t| t.name == *table_name)?;
                if index < tbl.rows.len() {
                    *selected_row = index;
                    Some(NavTarget::new(
                        "sql.row",
                        format!("{}:{}", tbl.name, index),
                        format!("Row #{}", index + 1),
                    ))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn current_selection_target(&self, store: &DemoStore) -> Option<NavTarget> {
        if let Some((rows, tags)) = self.list_source(store) {
            return self
                .list_state()
                .and_then(|ls| ls.cursor_target(&rows, &tags));
        }
        match &self.state {
            PanelState::SqlQueryView {
                table_name,
                selected_row,
            } => store
                .sql_tables
                .iter()
                .find(|t| t.name == *table_name)
                .filter(|t| *selected_row < t.rows.len())
                .map(|t| {
                    NavTarget::new(
                        "sql.row",
                        format!("{}:{}", t.name, *selected_row),
                        format!("Row #{}", *selected_row + 1),
                    )
                }),
            _ => None,
        }
    }

    pub fn execute_action(&mut self, action_id: &str, store: &mut DemoStore) -> ActionEffect {
        // Universal panel width controls
        if action_id == "width.narrow" {
            let next = PanelWidth::new(self.max_width.units().saturating_sub(2));
            self.max_width = next;
            return ActionEffect::Notify(
                format!("Panel max width set to {}/12 units", next.units()),
                Tone::Neutral,
            );
        }
        if action_id == "width.widen" {
            let next = PanelWidth::new(self.max_width.units().saturating_add(2));
            self.max_width = next;
            return ActionEffect::Notify(
                format!("Panel max width set to {}/12 units", next.units()),
                Tone::Neutral,
            );
        }

        // Universal ListView actions (work identically on every list panel!)
        if action_id == "list.filter"
            && let Some(ls) = self.list_state_mut()
        {
            ls.focus_filter();
            return ActionEffect::Notify("Type to search or enter `@` for filter tags".into(), Tone::Primary);
        }
        if action_id == "list.mark_all"
            && let Some((rows, tags)) = self.list_source(store)
            && let Some(ls) = self.list_state_mut()
        {
            let count = ls.mark_all_matching(&rows, &tags);
            return ActionEffect::Notify(format!("Marked {} matching item(s)", count), Tone::Primary);
        }
        if action_id == "list.clear_marks"
            && let Some(ls) = self.list_state_mut()
        {
            let n = ls.clear_marks();
            return ActionEffect::Notify(format!("Cleared {} mark(s)", n), Tone::Neutral);
        }
        if action_id == "list.open"
            && let Some(target) = self.current_selection_target(store)
        {
            return ActionEffect::OpenChild {
                target,
                preview: false,
            };
        }

        match &mut self.state {
            PanelState::MailInbox { .. } => {
                let (rows, tags) = self.list_source(store).unwrap_or_default();
                let targets = self
                    .list_state()
                    .map(|ls| ls.action_target_keys(&rows, &tags))
                    .unwrap_or_default();

                match action_id {
                    "inbox.compose" => ActionEffect::OpenChild {
                        target: NavTarget::new("mail.draft", "new", "New Email Draft"),
                        preview: false,
                    },
                    "inbox.batch_archive" => {
                        let mut count = 0;
                        for t in &mut store.threads {
                            if targets.contains(&t.id) && !t.archived {
                                t.archived = true;
                                t.unread = false;
                                count += 1;
                            }
                        }
                        if let Some(ls) = self.list_state_mut() {
                            for k in &targets {
                                ls.marks.remove(k);
                            }
                        }
                        ActionEffect::Notify(
                            format!("Archived {} thread(s)", count),
                            Tone::Warning,
                        )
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
                        ActionEffect::Notify(
                            format!("Marked {} thread(s) read", count),
                            Tone::Positive,
                        )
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
                        ActionEffect::Notify(
                            format!("Toggled star on {} thread(s)", count),
                            Tone::Preview,
                        )
                    }
                    "inbox.restore_archived" => {
                        let mut count = 0;
                        for t in &mut store.threads {
                            if t.archived {
                                t.archived = false;
                                count += 1;
                            }
                        }
                        ActionEffect::Notify(
                            format!("Restored {} archived thread(s)", count),
                            Tone::Positive,
                        )
                    }
                    _ => ActionEffect::None,
                }
            }
            PanelState::FilesDir { .. } => {
                let (rows, tags) = self.list_source(store).unwrap_or_default();
                let targets = self
                    .list_state()
                    .map(|ls| ls.action_target_keys(&rows, &tags))
                    .unwrap_or_default();

                match action_id {
                    "files.batch_delete" => {
                        let mut count = 0;
                        for f in &mut store.files {
                            if targets.contains(&f.path) && !f.is_dir {
                                f.deleted = true;
                                count += 1;
                            }
                        }
                        if let Some(ls) = self.list_state_mut() {
                            for k in &targets {
                                ls.marks.remove(k);
                            }
                        }
                        if count == 0 {
                            ActionEffect::Notify("Skipped directories — select files to remove".into(), Tone::Warning)
                        } else {
                            ActionEffect::Notify(format!("Removed {} file(s)", count), Tone::Danger)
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
                        ActionEffect::Notify(format!("Restored {} file(s)", count), Tone::Positive)
                    }
                    _ => ActionEffect::None,
                }
            }
            PanelState::ContactsList { .. } => {
                let (rows, tags) = self.list_source(store).unwrap_or_default();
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
                        ActionEffect::OpenChild {
                            target: NavTarget::new(
                                "mail.draft",
                                format!("group:{}", emails.join(", ")),
                                format!("Draft to {} people", emails.len()),
                            ),
                            preview: false,
                        }
                    }
                    _ => ActionEffect::None,
                }
            }
            PanelState::MailThread { thread_id } => {
                let tid = thread_id.clone();
                match action_id {
                    "thread.reply" => ActionEffect::OpenChild {
                        target: NavTarget::new("mail.draft", &tid, "Reply Draft"),
                        preview: false,
                    },
                    "thread.contact" => {
                        if let Some(t) = store.threads.iter().find(|t| t.id == tid) {
                            ActionEffect::OpenChild {
                                target: NavTarget::new("contacts.card", &t.from_contact_id, &t.from_name),
                                preview: false,
                            }
                        } else {
                            ActionEffect::None
                        }
                    }
                    "thread.toggle_star" => {
                        if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
                            t.starred = !t.starred;
                            ActionEffect::Notify(
                                if t.starred {
                                    format!("Starred \"{}\"", t.subject)
                                } else {
                                    format!("Unstarred \"{}\"", t.subject)
                                },
                                Tone::Preview,
                            )
                        } else {
                            ActionEffect::None
                        }
                    }
                    "thread.toggle_read" => {
                        if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
                            t.unread = !t.unread;
                            ActionEffect::Notify(
                                if t.unread {
                                    "Marked thread unread".into()
                                } else {
                                    "Marked thread read".into()
                                },
                                Tone::Neutral,
                            )
                        } else {
                            ActionEffect::None
                        }
                    }
                    "thread.archive" => {
                        if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
                            t.archived = true;
                            t.unread = false;
                            ActionEffect::Notify(
                                format!("Archived \"{}\"", t.subject),
                                Tone::Warning,
                            )
                        } else {
                            ActionEffect::None
                        }
                    }
                    _ => ActionEffect::None,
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
                    ActionEffect::Notify(format!("Sent \"{}\" to {}", subject, to), Tone::Positive)
                }
                "draft.append_bullet" => {
                    let mut next = body.current().clone();
                    next.push_str("\n- Follow-up: verified reusable ListView + 4u..12u bounds.");
                    body.commit(next);
                    ActionEffect::Notify("Added note to draft (Cmd+Z undoes locally)".into(), Tone::Primary)
                }
                "draft.undo" => match self.local_undo() {
                    Ok(msg) => ActionEffect::Notify(msg, Tone::Neutral),
                    Err(msg) => ActionEffect::Notify(msg, Tone::Warning),
                },
                "draft.redo" => match self.local_redo() {
                    Ok(msg) => ActionEffect::Notify(msg, Tone::Neutral),
                    Err(msg) => ActionEffect::Notify(msg, Tone::Warning),
                },
                _ => ActionEffect::None,
            },
            PanelState::ContactCard { contact_id } => {
                let cid = contact_id.clone();
                match action_id {
                    "contact.open_thread" => {
                        if let Some(c) = store.contacts.iter().find(|c| c.id == cid)
                            && let Some(tid) = &c.primary_thread_id
                        {
                            ActionEffect::OpenChild {
                                target: NavTarget::new("mail.thread", tid, "Recent Thread"),
                                preview: false,
                            }
                        } else {
                            ActionEffect::None
                        }
                    }
                    "contact.compose" => {
                        if let Some(c) = store.contacts.iter().find(|c| c.id == cid) {
                            ActionEffect::OpenChild {
                                target: NavTarget::new("mail.draft", "new", format!("Mail {}", c.name)),
                                preview: false,
                            }
                        } else {
                            ActionEffect::None
                        }
                    }
                    _ => ActionEffect::None,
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
                    if let Some(n) = store.notes.iter_mut().find(|n| n.id == *note_id) {
                        n.initial_body = saved_body.clone();
                        n.updated = "Saved just now".into();
                    }
                    ActionEffect::Notify(format!("Saved \"{}\"", title), Tone::Positive)
                }
                "note.append_thought" => {
                    let mut next = body.current().clone();
                    next.push_str("\n\n— Added note: Reusable ListView unifies search, marks, and preview.");
                    body.commit(next);
                    ActionEffect::Notify("Appended revision (Cmd+Z undoes locally)".into(), Tone::Primary)
                }
                "note.backlinks" => ActionEffect::OpenChild {
                    target: NavTarget::new("notes.backlinks", note_id.clone(), "Backlinks"),
                    preview: true,
                },
                "note.undo" => match self.local_undo() {
                    Ok(msg) => ActionEffect::Notify(msg, Tone::Neutral),
                    Err(msg) => ActionEffect::Notify(msg, Tone::Warning),
                },
                "note.redo" => match self.local_redo() {
                    Ok(msg) => ActionEffect::Notify(msg, Tone::Neutral),
                    Err(msg) => ActionEffect::Notify(msg, Tone::Warning),
                },
                _ => ActionEffect::None,
            },
            PanelState::MilestoneDetail {
                selected, tasks, ..
            } => match action_id {
                "milestone.toggle_task" => {
                    let mut next = tasks.current().clone();
                    if let Some(item) = next.get_mut(*selected) {
                        item.checked = !item.checked;
                        let label = item.label.clone();
                        let done = item.checked;
                        tasks.commit(next);
                        ActionEffect::Notify(
                            format!(
                                "{} \"{}\" (Cmd+Z undoes locally)",
                                if done { "Completed" } else { "Reopened" },
                                label
                            ),
                            if done { Tone::Positive } else { Tone::Neutral },
                        )
                    } else {
                        ActionEffect::None
                    }
                }
                "milestone.add_task" => {
                    let mut next = tasks.current().clone();
                    let n = next.len() + 1;
                    next.push(CheckItem {
                        id: format!("t-new-{}", n),
                        label: format!("Iterate prototype feedback item #{}", n),
                        detail: Some("Added interactively — supports panel-local undo".into()),
                        checked: false,
                        tag: Some(("New".into(), Tone::Primary)),
                    });
                    *selected = next.len() - 1;
                    tasks.commit(next);
                    ActionEffect::Notify("Added task to checklist (Cmd+Z undoes locally)".into(), Tone::Primary)
                }
                "milestone.undo" => match self.local_undo() {
                    Ok(msg) => ActionEffect::Notify(msg, Tone::Neutral),
                    Err(msg) => ActionEffect::Notify(msg, Tone::Warning),
                },
                "milestone.redo" => match self.local_redo() {
                    Ok(msg) => ActionEffect::Notify(msg, Tone::Neutral),
                    Err(msg) => ActionEffect::Notify(msg, Tone::Warning),
                },
                _ => ActionEffect::None,
            },
            PanelState::SqlQueryView { .. } => match action_id {
                "sql.inspect_row" => self
                    .current_selection_target(store)
                    .map(|target| ActionEffect::OpenChild {
                        target,
                        preview: true,
                    })
                    .unwrap_or(ActionEffect::None),
                _ => ActionEffect::None,
            },
            PanelState::AgentConversation { session_id } => {
                let sid = session_id.clone();
                match action_id {
                    "agent.ask_followup" => {
                        if let Some(s) = store.agent_sessions.iter_mut().find(|s| s.id == sid) {
                            let n = s.turns.len() + 1;
                            s.turns.push(TimelineEntry {
                                id: format!("at-{}", n),
                                author: "Shell Auditor".into(),
                                role: Some("Live check".into()),
                                timestamp: "Just now".into(),
                                body: "All invariants healthy: single ListView powers every collection; every panel has at most 1 parent and 1 child; all text is selectable by default.".into(),
                                tone: Tone::Positive,
                            });
                            ActionEffect::Notify("Agent ran live workspace audit".into(), Tone::Positive)
                        } else {
                            ActionEffect::None
                        }
                    }
                    _ => ActionEffect::None,
                }
            }
            _ => ActionEffect::None,
        }
    }

    pub fn render_view(&self, store: &DemoStore) -> PanelView {
        match &self.state {
            PanelState::MailInbox { list } => {
                let (rows, tags) = self.list_source(store).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                let unread_count = store.threads.iter().filter(|t| !t.archived && t.unread).count();
                let archived_count = store.threads.iter().filter(|t| t.archived).count();
                let marks = vm.marked_count;

                let doc = UiDocument::new(vec![
                    Block::Hero {
                        eyebrow: Some("MAIL · REUSABLE LISTVIEW".into()),
                        title: "inbox".into(),
                        subtitle: Some("Type `/` to filter (@unread, @from:), Space to mark, arrows to live-preview.".into()),
                    },
                    Block::StatStrip(vec![
                        StatItem {
                            label: "UNREAD".into(),
                            value: unread_count.to_string(),
                            detail: None,
                            tone: if unread_count > 0 { Tone::Primary } else { Tone::Neutral },
                        },
                        StatItem {
                            label: "SHOWN".into(),
                            value: format!("{}/{}", vm.matched_count, vm.total_count),
                            detail: None,
                            tone: Tone::Neutral,
                        },
                        StatItem {
                            label: "MARKED".into(),
                            value: marks.to_string(),
                            detail: None,
                            tone: if marks > 0 { Tone::Positive } else { Tone::Neutral },
                        },
                    ]),
                    Block::ListView(vm),
                ]);

                let mut actions = vec![
                    PanelAction::new("list.open", "Open")
                        .shortcut("↵")
                        .tone(Tone::Primary)
                        .description("Focus selected thread"),
                    PanelAction::new("list.filter", "Filter")
                        .shortcut("/")
                        .description("Focus inline @tag search field"),
                    PanelAction::new("inbox.compose", "Compose")
                        .shortcut("c")
                        .description("Open new email draft child panel"),
                ];
                if marks > 0 {
                    actions.push(
                        PanelAction::new("inbox.batch_archive", format!("Archive ({})", marks))
                            .shortcut("e")
                            .tone(Tone::Danger)
                            .description("Archive all marked threads (including hidden marks)"),
                    );
                    actions.push(
                        PanelAction::new("inbox.batch_read", format!("Mark Read ({})", marks))
                            .shortcut("m")
                            .tone(Tone::Positive)
                            .description("Mark all selected threads as read"),
                    );
                    actions.push(
                        PanelAction::new("inbox.batch_star", format!("Star ({})", marks))
                            .shortcut("s")
                            .tone(Tone::Preview)
                            .description("Toggle star on all marked threads"),
                    );
                    actions.push(
                        PanelAction::new("list.clear_marks", format!("Clear ({})", marks))
                            .shortcut("Esc")
                            .description("Clear multi-selection marks"),
                    );
                } else {
                    actions.push(
                        PanelAction::new("list.mark_all", "Mark All")
                            .shortcut("⌘A")
                            .description("Multi-select all matching threads"),
                    );
                }
                if archived_count > 0 {
                    actions.push(
                        PanelAction::new("inbox.restore_archived", format!("Restore ({})", archived_count))
                            .shortcut("x")
                            .tone(Tone::Positive)
                            .description("Restore archived threads"),
                    );
                }

                let filter_clause = if list.filter_text.trim().is_empty() {
                    String::new()
                } else {
                    format!(" AND /* filter: {} */", list.filter_text.trim())
                };

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Mail Inbox".into(),
                    eyebrow: "MAIL".into(),
                    title: "Inbox".into(),
                    about: format!("Primary inbox ({} unread, {} marked)", unread_count, marks),
                    max_width: self.max_width,
                    document: doc,
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "list_inbox_threads".into(),
                        sql: format!(
                            "SELECT id, subject, sender_id, unread, starred, updated_at\nFROM mail_threads\nWHERE archived = 0{}\nORDER BY updated_at DESC;",
                            filter_clause
                        ),
                        rows_returned: rows.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::FilesDir { dir_path, list } => {
                let (rows, tags) = self.list_source(store).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                let marks = vm.marked_count;
                let deleted_count = store.files.iter().filter(|f| f.deleted).count();
                let dir_name = dir_path.rsplit('/').next().unwrap_or("files");

                let mut actions = vec![
                    PanelAction::new("list.open", "Open")
                        .shortcut("↵")
                        .tone(Tone::Primary)
                        .description("Enter directory or focus file card"),
                    PanelAction::new("list.filter", "Filter")
                        .shortcut("/")
                        .description("Filter by @dir, @ext:rs, @recent, or name"),
                ];
                if marks > 0 {
                    actions.push(
                        PanelAction::new("files.batch_delete", format!("Remove ({})", marks))
                            .shortcut("d")
                            .tone(Tone::Danger)
                            .description("Remove marked files"),
                    );
                    actions.push(
                        PanelAction::new("list.clear_marks", format!("Clear ({})", marks))
                            .shortcut("Esc")
                            .description("Clear marks"),
                    );
                } else {
                    actions.push(
                        PanelAction::new("list.mark_all", "Mark All")
                            .shortcut("⌘A")
                            .description("Mark all matching entries"),
                    );
                }
                if deleted_count > 0 {
                    actions.push(
                        PanelAction::new("files.restore_all", format!("Restore ({})", deleted_count))
                            .shortcut("x")
                            .tone(Tone::Positive)
                            .description("Restore removed files"),
                    );
                }

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "File Browser".into(),
                    eyebrow: "FILES".into(),
                    title: format!("{}/", dir_name),
                    about: format!("Directory listing of {} ({} entries)", dir_path, rows.len()),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Block::Hero {
                            eyebrow: Some(format!("FILES · {}", dir_path.to_uppercase())),
                            title: format!("{}/", dir_name),
                            subtitle: Some("Folders preview as nested ListViews; files preview as inspectable cards.".into()),
                        },
                        Block::ListView(vm),
                    ]),
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "dir_entries".into(),
                        sql: format!("SELECT path, is_dir, ext, size, modified_at FROM fs_entries WHERE parent = '{}';", dir_path),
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
                        kind_label: "File Card".into(),
                        eyebrow: "FILE".into(),
                        title: f.name.clone(),
                        about: format!("File {} ({})", f.path, f.size),
                        max_width: self.max_width,
                        document: UiDocument::new(vec![
                            Block::Hero {
                                eyebrow: Some(format!(
                                    "FILE · {}",
                                    f.ext.as_deref().unwrap_or("TEXT").to_uppercase()
                                )),
                                title: f.name.clone(),
                                subtitle: Some(f.summary.clone()),
                            },
                            Block::MetaGrid(vec![
                                MetaEntry {
                                    key: "PATH".into(),
                                    value: f.path.clone(),
                                    link: None,
                                },
                                MetaEntry {
                                    key: "SIZE".into(),
                                    value: f.size.clone(),
                                    link: None,
                                },
                                MetaEntry {
                                    key: "MODIFIED".into(),
                                    value: f.modified.clone(),
                                    link: None,
                                },
                            ]),
                            Block::Code {
                                language: f.ext.clone().unwrap_or_else(|| "TEXT".into()).to_uppercase(),
                                caption: Some("PREVIEW".into()),
                                content: f.preview_content.clone(),
                            },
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
                    None => PanelView {
                        id: self.id,
                        key: self.key.clone(),
                        kind_label: "File Card".into(),
                        eyebrow: "FILE".into(),
                        title: "File not found".into(),
                        about: "Missing file".into(),
                        max_width: self.max_width,
                        document: UiDocument::default(),
                        actions: Vec::new(),
                        sql_queries: Vec::new(),
                        supports_local_undo: false,
                        is_editable: false,
                    },
                }
            }
            PanelState::MailThread { thread_id } => {
                let thread = store.threads.iter().find(|t| t.id == *thread_id);
                match thread {
                    Some(t) => {
                        let status_text = match (t.archived, t.unread, t.starred) {
                            (true, _, _) => "Archived",
                            (false, true, true) => "Unread · Starred",
                            (false, true, false) => "Unread",
                            (false, false, true) => "Read · Starred",
                            (false, false, false) => "Read",
                        };

                        let timeline: Vec<TimelineEntry> = t
                            .messages
                            .iter()
                            .map(|m| TimelineEntry {
                                id: m.id.clone(),
                                author: m.sender.clone(),
                                role: Some(m.role.clone()),
                                timestamp: m.timestamp.clone(),
                                body: m.body.clone(),
                                tone: if m.sender == "You" { Tone::Primary } else { Tone::Neutral },
                            })
                            .collect();

                        let doc = UiDocument::new(vec![
                            Block::Hero {
                                eyebrow: Some(format!(
                                    "THREAD · {}",
                                    t.tag.as_deref().unwrap_or("GENERAL").to_uppercase()
                                )),
                                title: t.subject.clone(),
                                subtitle: None,
                            },
                            Block::MetaGrid(vec![
                                MetaEntry {
                                    key: "FROM".into(),
                                    value: format!("{} <{}>", t.from_name, t.from_email),
                                    link: Some(NavTarget::new(
                                        "contacts.card",
                                        &t.from_contact_id,
                                        &t.from_name,
                                    )),
                                },
                                MetaEntry {
                                    key: "STATUS".into(),
                                    value: status_text.into(),
                                    link: None,
                                },
                                MetaEntry {
                                    key: "MESSAGES".into(),
                                    value: format!("{} in thread", t.messages.len()),
                                    link: None,
                                },
                            ]),
                            Block::Divider {
                                label: Some("CONVERSATION".into()),
                            },
                            Block::Timeline(timeline),
                        ]);

                        let actions = vec![
                            PanelAction::new("thread.reply", "Reply")
                                .shortcut("r")
                                .preview_shortcut("⇧R")
                                .tone(Tone::Primary)
                                .description("Open a reply draft child panel"),
                            PanelAction::new(
                                "thread.toggle_star",
                                if t.starred { "Unstar" } else { "Star" },
                            )
                            .shortcut("s")
                            .preview_shortcut("⇧S")
                            .tone(Tone::Preview)
                            .description("Toggle star on this thread"),
                            PanelAction::new(
                                "thread.toggle_read",
                                if t.unread { "Mark Read" } else { "Mark Unread" },
                            )
                            .shortcut("m")
                            .preview_shortcut("⇧M")
                            .description("Toggle unread state"),
                            PanelAction::new("thread.contact", "Sender")
                                .shortcut("p")
                                .description("Open sender contact card as child panel"),
                            PanelAction::new("thread.archive", "Archive")
                                .shortcut("e")
                                .preview_shortcut("⇧E")
                                .tone(Tone::Danger)
                                .enabled(!t.archived)
                                .description("Archive thread out of inbox"),
                        ];

                        PanelView {
                            id: self.id,
                            key: self.key.clone(),
                            kind_label: "Mail Thread".into(),
                            eyebrow: "THREAD".into(),
                            title: t.subject.clone(),
                            about: format!(
                                "Email thread from {} ({} messages)",
                                t.from_name,
                                t.messages.len()
                            ),
                            max_width: self.max_width,
                            document: doc,
                            actions,
                            sql_queries: vec![
                                SqlQuery {
                                    name: "load_thread_header".into(),
                                    sql: format!("SELECT * FROM mail_threads WHERE id = '{}';", t.id),
                                    rows_returned: 1,
                                },
                                SqlQuery {
                                    name: "load_thread_messages".into(),
                                    sql: format!(
                                        "SELECT id, sender, body, sent_at FROM mail_messages\nWHERE thread_id = '{}'\nORDER BY sent_at ASC;",
                                        t.id
                                    ),
                                    rows_returned: t.messages.len(),
                                },
                            ],
                            supports_local_undo: false,
                            is_editable: false,
                        }
                    }
                    None => PanelView {
                        id: self.id,
                        key: self.key.clone(),
                        kind_label: "Mail Thread".into(),
                        eyebrow: "THREAD".into(),
                        title: "Thread not found".into(),
                        about: "Missing thread record".into(),
                        max_width: self.max_width,
                        document: UiDocument::new(vec![Block::Prose(vec![ProseParagraph {
                            kind: ProseKind::Body,
                            text: "This thread is no longer present in the local store.".into(),
                        }])]),
                        actions: Vec::new(),
                        sql_queries: Vec::new(),
                        supports_local_undo: false,
                        is_editable: false,
                    },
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
                    format!(
                        "Local undo depth: {} · redo: {} · Click to type or press Cmd+Z",
                        body.undo_depth(),
                        body.redo_depth()
                    )
                };
                let doc = UiDocument::new(vec![
                    Block::Hero {
                        eyebrow: Some("COMPOSE · LOCAL UNDO".into()),
                        title: subject.clone(),
                        subtitle: None,
                    },
                    Block::MetaGrid(vec![
                        MetaEntry {
                            key: "TO".into(),
                            value: to.clone(),
                            link: None,
                        },
                        MetaEntry {
                            key: "STATE".into(),
                            value: if *sent { "Delivered".into() } else { "Draft (editable)".into() },
                            link: None,
                        },
                    ]),
                    Block::Editor {
                        label: "MESSAGE BODY".into(),
                        content: body.current().clone(),
                        placeholder: "Write your message...".into(),
                        status,
                        can_undo: body.can_undo(),
                        can_redo: body.can_redo(),
                    },
                ]);

                let actions = vec![
                    PanelAction::new("draft.send", if *sent { "Sent" } else { "Send" })
                        .shortcut("⌘↵")
                        .tone(Tone::Positive)
                        .enabled(!*sent)
                        .description("Send this email draft"),
                    PanelAction::new("draft.append_bullet", "Insert Note")
                        .shortcut("a")
                        .enabled(!*sent)
                        .description("Insert a follow-up bullet (test Cmd+Z local undo)"),
                    PanelAction::new("draft.undo", "Undo")
                        .shortcut("⌘Z")
                        .enabled(body.can_undo() && !*sent)
                        .description("Local panel undo for this draft"),
                    PanelAction::new("draft.redo", "Redo")
                        .shortcut("⇧⌘Z")
                        .enabled(body.can_redo() && !*sent)
                        .description("Local panel redo for this draft"),
                ];

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Mail Draft".into(),
                    eyebrow: "DRAFT".into(),
                    title: subject.clone(),
                    about: format!("Compose draft to {} (supports local undo/redo)", to),
                    max_width: self.max_width,
                    document: doc,
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "load_draft_state".into(),
                        sql: format!(
                            "SELECT to_addr, subject, body FROM mail_drafts WHERE key = '{}';",
                            self.key.arg
                        ),
                        rows_returned: 1,
                    }],
                    supports_local_undo: true,
                    is_editable: !*sent,
                }
            }
            PanelState::ContactsList { list } => {
                let (rows, tags) = self.list_source(store).unwrap_or_default();
                let vm = list.project(&rows, &tags);
                let marks = vm.marked_count;

                let mut actions = vec![
                    PanelAction::new("list.open", "Open Contact")
                        .shortcut("↵")
                        .tone(Tone::Primary)
                        .description("Focus the selected contact card"),
                    PanelAction::new("list.filter", "Filter")
                        .shortcut("/")
                        .description("Filter by @loc:, @role:, or name"),
                ];
                if marks > 0 {
                    actions.push(
                        PanelAction::new("contacts.batch_email", format!("Email ({})", marks))
                            .shortcut("c")
                            .tone(Tone::Positive)
                            .description("Draft a group email to all marked contacts"),
                    );
                    actions.push(
                        PanelAction::new("list.clear_marks", format!("Clear ({})", marks))
                            .shortcut("Esc")
                            .description("Clear marks"),
                    );
                }

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Contacts Directory".into(),
                    eyebrow: "PEOPLE".into(),
                    title: "Contacts".into(),
                    about: format!("Directory of {} collaborators", store.contacts.len()),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Block::Hero {
                            eyebrow: Some("DIRECTORY · REUSABLE LISTVIEW".into()),
                            title: "contacts".into(),
                            subtitle: Some("Filter by @loc or mark multiple people to compose a group email.".into()),
                        },
                        Block::ListView(vm),
                    ]),
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "list_contacts".into(),
                        sql: "SELECT id, name, role, email, location FROM contacts ORDER BY name ASC;".into(),
                        rows_returned: store.contacts.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::ContactCard { contact_id } => {
                let contact = store.contacts.iter().find(|c| c.id == *contact_id);
                match contact {
                    Some(c) => {
                        let doc = UiDocument::new(vec![
                            Block::Hero {
                                eyebrow: Some("CONTACT PROFILE".into()),
                                title: c.name.clone(),
                                subtitle: Some(c.role.clone()),
                            },
                            Block::MetaGrid(vec![
                                MetaEntry {
                                    key: "EMAIL".into(),
                                    value: c.email.clone(),
                                    link: None,
                                },
                                MetaEntry {
                                    key: "LOCATION".into(),
                                    value: c.location.clone(),
                                    link: None,
                                },
                            ]),
                            Block::Divider {
                                label: Some("NOTES".into()),
                            },
                            Block::Prose(vec![ProseParagraph {
                                kind: ProseKind::Body,
                                text: c.notes.clone(),
                            }]),
                        ]);

                        let mut actions = vec![PanelAction::new("contact.compose", "Send Mail")
                            .shortcut("c")
                            .tone(Tone::Primary)
                            .description("Draft an email to this contact")];
                        if c.primary_thread_id.is_some() {
                            actions.push(
                                PanelAction::new("contact.open_thread", "Recent Thread")
                                    .shortcut("t")
                                    .description("Open latest thread with this person"),
                            );
                        }

                        PanelView {
                            id: self.id,
                            key: self.key.clone(),
                            kind_label: "Contact Card".into(),
                            eyebrow: "PERSON".into(),
                            title: c.name.clone(),
                            about: format!("{} ({})", c.role, c.email),
                            max_width: self.max_width,
                            document: doc,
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
                    None => PanelView {
                        id: self.id,
                        key: self.key.clone(),
                        kind_label: "Contact Card".into(),
                        eyebrow: "PERSON".into(),
                        title: "Unknown Contact".into(),
                        about: "Contact not found".into(),
                        max_width: self.max_width,
                        document: UiDocument::default(),
                        actions: Vec::new(),
                        sql_queries: Vec::new(),
                        supports_local_undo: false,
                        is_editable: false,
                    },
                }
            }
            PanelState::NotesIndex { list } => {
                let (rows, tags) = self.list_source(store).unwrap_or_default();
                let vm = list.project(&rows, &tags);

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Notes Index".into(),
                    eyebrow: "NOTES".into(),
                    title: "Notes".into(),
                    about: format!("{} architecture and design notes", store.notes.len()),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Block::Hero {
                            eyebrow: Some("KNOWLEDGE · REUSABLE LISTVIEW".into()),
                            title: "notes".into(),
                            subtitle: Some("Plain-text documents with @tag filtering and local Cmd+Z undo.".into()),
                        },
                        Block::ListView(vm),
                    ]),
                    actions: vec![
                        PanelAction::new("list.open", "Open Note")
                            .shortcut("↵")
                            .tone(Tone::Primary)
                            .description("Open selected note for reading and editing"),
                        PanelAction::new("list.filter", "Filter")
                            .shortcut("/")
                            .description("Filter notes by @tag or body text"),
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
                    "{} words · {} · Local undo: {} / redo: {}",
                    words,
                    if dirty { "Unsaved changes" } else { "Saved" },
                    body.undo_depth(),
                    body.redo_depth()
                );

                let doc = UiDocument::new(vec![
                    Block::Hero {
                        eyebrow: Some("NOTE EDITOR · PANEL-LOCAL UNDO".into()),
                        title: title.clone(),
                        subtitle: Some("Cmd+Z and Cmd+Shift+Z apply strictly to this note's text.".into()),
                    },
                    Block::Editor {
                        label: "DOCUMENT".into(),
                        content: body.current().clone(),
                        placeholder: "Start typing...".into(),
                        status,
                        can_undo: body.can_undo(),
                        can_redo: body.can_redo(),
                    },
                ]);

                let actions = vec![
                    PanelAction::new("note.save", if dirty { "Save *" } else { "Saved" })
                        .shortcut("⌘S")
                        .tone(if dirty { Tone::Positive } else { Tone::Neutral })
                        .enabled(dirty)
                        .description("Persist changes to local note store"),
                    PanelAction::new("note.append_thought", "Append Line")
                        .shortcut("a")
                        .tone(Tone::Primary)
                        .description("Append a sample revision to test panel-local Cmd+Z"),
                    PanelAction::new("note.backlinks", "Backlinks")
                        .shortcut("b")
                        .tone(Tone::Preview)
                        .description("Preview linked panels referencing this note"),
                    PanelAction::new("note.undo", "Undo")
                        .shortcut("⌘Z")
                        .enabled(body.can_undo())
                        .description("Undo last local edit in this note"),
                    PanelAction::new("note.redo", "Redo")
                        .shortcut("⇧⌘Z")
                        .enabled(body.can_redo())
                        .description("Redo local edit in this note"),
                ];

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Note Editor".into(),
                    eyebrow: "NOTE".into(),
                    title: title.clone(),
                    about: format!("Editable note '{}' ({} words, local undo enabled)", title, words),
                    max_width: self.max_width,
                    document: doc,
                    actions,
                    sql_queries: vec![SqlQuery {
                        name: "load_note_body".into(),
                        sql: format!("SELECT id, title, body, updated_at FROM notes WHERE id = '{}';", note_id),
                        rows_returned: 1,
                    }],
                    supports_local_undo: true,
                    is_editable: true,
                }
            }
            PanelState::NoteBacklinks { note_id, list } => {
                let (rows, tags) = self.list_source(store).unwrap_or_default();
                let vm = list.project(&rows, &tags);

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Note Backlinks".into(),
                    eyebrow: "BACKLINKS".into(),
                    title: "Backlinks".into(),
                    about: format!("{} references to note '{}'", rows.len(), note_id),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Block::Hero {
                            eyebrow: Some("GRAPH · REFERENCES".into()),
                            title: "backlinks".into(),
                            subtitle: Some("Panels linking to this document.".into()),
                        },
                        Block::ListView(vm),
                    ]),
                    actions: vec![PanelAction::new("list.open", "Open Target")
                        .shortcut("↵")
                        .tone(Tone::Primary)
                        .description("Open the referenced panel as a child")],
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
                let (rows, tags) = self.list_source(store).unwrap_or_default();
                let vm = list.project(&rows, &tags);

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Roadmap".into(),
                    eyebrow: "TASKS".into(),
                    title: "Roadmap".into(),
                    about: "Superapp v2 milestones and deliverables".into(),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Block::Hero {
                            eyebrow: Some("PLANNING · REUSABLE LISTVIEW".into()),
                            title: "roadmap".into(),
                            subtitle: Some("Filter by @phase or @owner and preview checklists.".into()),
                        },
                        Block::ListView(vm),
                    ]),
                    actions: vec![
                        PanelAction::new("list.open", "Open Milestone")
                            .shortcut("↵")
                            .tone(Tone::Primary)
                            .description("Open selected milestone checklist"),
                        PanelAction::new("list.filter", "Filter")
                            .shortcut("/")
                            .description("Filter milestones"),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "list_milestones".into(),
                        sql: "SELECT id, title, phase, owner FROM milestones ORDER BY sort_order ASC;".into(),
                        rows_returned: store.milestones.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::MilestoneDetail {
                milestone_id,
                selected,
                tasks,
            } => {
                let ms = store.milestones.iter().find(|m| m.id == *milestone_id);
                let title = ms.map(|m| m.title.clone()).unwrap_or_else(|| "Milestone".into());
                let summary = ms.map(|m| m.summary.clone()).unwrap_or_default();
                let items = tasks.current().clone();
                let done = items.iter().filter(|i| i.checked).count();
                let total = items.len();
                let sel = (*selected).min(total.saturating_sub(1));

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Milestone Checklist".into(),
                    eyebrow: "MILESTONE".into(),
                    title: title.clone(),
                    about: format!("{} ({}/{} tasks done, local undo enabled)", title, done, total),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Block::Hero {
                            eyebrow: Some("MILESTONE · LOCAL UNDO".into()),
                            title: title.clone(),
                            subtitle: Some(summary),
                        },
                        Block::StatStrip(vec![
                            StatItem {
                                label: "COMPLETED".into(),
                                value: format!("{}/{}", done, total),
                                detail: None,
                                tone: Tone::Positive,
                            },
                            StatItem {
                                label: "UNDO STACK".into(),
                                value: tasks.undo_depth().to_string(),
                                detail: None,
                                tone: Tone::Neutral,
                            },
                        ]),
                        Block::Divider {
                            label: Some("DELIVERABLES".into()),
                        },
                        Block::Checklist {
                            id: "milestone-checks".into(),
                            items,
                            selected: sel,
                        },
                    ]),
                    actions: vec![
                        PanelAction::new("milestone.toggle_task", "Toggle Done")
                            .shortcut("Space")
                            .tone(Tone::Primary)
                            .description("Toggle completion on selected task"),
                        PanelAction::new("milestone.add_task", "Add Task")
                            .shortcut("n")
                            .description("Append a new deliverable item"),
                        PanelAction::new("milestone.undo", "Undo")
                            .shortcut("⌘Z")
                            .enabled(tasks.can_undo())
                            .description("Undo last checklist edit in this panel"),
                        PanelAction::new("milestone.redo", "Redo")
                            .shortcut("⇧⌘Z")
                            .enabled(tasks.can_redo())
                            .description("Redo checklist edit in this panel"),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "load_milestone_tasks".into(),
                        sql: format!("SELECT id, label, checked FROM tasks WHERE milestone_id = '{}';", milestone_id),
                        rows_returned: total,
                    }],
                    supports_local_undo: true,
                    is_editable: false,
                }
            }
            PanelState::SqlTables { list } => {
                let (rows, tags) = self.list_source(store).unwrap_or_default();
                let vm = list.project(&rows, &tags);

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "SQL Tables".into(),
                    eyebrow: "DATA".into(),
                    title: "SQL Tables".into(),
                    about: "Local SQLite tables backing Superapp panels".into(),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Block::Hero {
                            eyebrow: Some("SUBSTRATE · SQLITE".into()),
                            title: "tables".into(),
                            subtitle: Some("Every panel declares its SQL provenance in Context.".into()),
                        },
                        Block::ListView(vm),
                    ]),
                    actions: vec![
                        PanelAction::new("list.open", "Query Table")
                            .shortcut("↵")
                            .tone(Tone::Primary)
                            .description("Open table query results"),
                        PanelAction::new("list.filter", "Filter")
                            .shortcut("/")
                            .description("Filter tables by name or schema"),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "sqlite_master_tables".into(),
                        sql: "SELECT name, sql FROM sqlite_master WHERE type = 'table' ORDER BY name;".into(),
                        rows_returned: store.sql_tables.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::SqlQueryView {
                table_name,
                selected_row,
            } => {
                let tbl = store
                    .sql_tables
                    .iter()
                    .find(|t| t.name == *table_name)
                    .or_else(|| store.sql_tables.first());
                match tbl {
                    Some(t) => {
                        let sel = (*selected_row).min(t.rows.len().saturating_sub(1));
                        let rows: Vec<TableRow> = t
                            .rows
                            .iter()
                            .enumerate()
                            .map(|(i, cells)| TableRow {
                                id: format!("row-{}", i),
                                cells: cells.clone(),
                                target: Some(NavTarget::new(
                                    "sql.row",
                                    format!("{}:{}", t.name, i),
                                    format!("{} #{}", t.name, i + 1),
                                )),
                            })
                            .collect();
                        let query_sql = format!("SELECT * FROM {} LIMIT 50;", t.name);

                        PanelView {
                            id: self.id,
                            key: self.key.clone(),
                            kind_label: "SQL Query".into(),
                            eyebrow: "QUERY".into(),
                            title: t.name.clone(),
                            about: format!("Query view on '{}' ({} rows)", t.name, t.rows.len()),
                            max_width: self.max_width,
                            document: UiDocument::new(vec![
                                Block::Hero {
                                    eyebrow: Some("SQL QUERY · 8/12 UNITS".into()),
                                    title: t.name.clone(),
                                    subtitle: Some(t.description.clone()),
                                },
                                Block::Code {
                                    language: "SQL".into(),
                                    caption: Some("ACTIVE STATEMENT".into()),
                                    content: query_sql.clone(),
                                },
                                Block::Table {
                                    id: format!("tbl-{}", t.name),
                                    columns: t.columns.clone(),
                                    rows,
                                    selected: sel,
                                },
                            ]),
                            actions: vec![
                                PanelAction::new("sql.inspect_row", "Inspect Row")
                                    .shortcut("↵")
                                    .tone(Tone::Preview)
                                    .description("Open row inspector in Preview"),
                                PanelAction::new("width.narrow", "Narrower")
                                    .shortcut("-")
                                    .description("Shrink panel max width (min 4u)"),
                                PanelAction::new("width.widen", "Wider")
                                    .shortcut("+")
                                    .description("Expand panel max width (max 12u)"),
                            ],
                            sql_queries: vec![SqlQuery {
                                name: format!("query_{}", t.name),
                                sql: query_sql,
                                rows_returned: t.rows.len(),
                            }],
                            supports_local_undo: false,
                            is_editable: false,
                        }
                    }
                    None => PanelView {
                        id: self.id,
                        key: self.key.clone(),
                        kind_label: "SQL Query".into(),
                        eyebrow: "QUERY".into(),
                        title: table_name.clone(),
                        about: "Table not found".into(),
                        max_width: self.max_width,
                        document: UiDocument::default(),
                        actions: Vec::new(),
                        sql_queries: Vec::new(),
                        supports_local_undo: false,
                        is_editable: false,
                    },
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
                    kind_label: "Row Inspector".into(),
                    eyebrow: "RECORD".into(),
                    title: format!("{} #{}", table_name, row_index + 1),
                    about: format!("Single record view from table '{}'", table_name),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Block::Hero {
                            eyebrow: Some("ROW RECORD".into()),
                            title: format!("row #{}", row_index + 1),
                            subtitle: Some(format!("Table: {}", table_name)),
                        },
                        Block::MetaGrid(entries),
                        Block::Divider {
                            label: Some("SCHEMA".into()),
                        },
                        Block::Code {
                            language: "SQL".into(),
                            caption: Some("DDL".into()),
                            content: schema,
                        },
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
                let (rows, tags) = self.list_source(store).unwrap_or_default();
                let vm = list.project(&rows, &tags);

                PanelView {
                    id: self.id,
                    key: self.key.clone(),
                    kind_label: "Agent Sessions".into(),
                    eyebrow: "AGENTS".into(),
                    title: "Agents".into(),
                    about: "Context-driven agent sessions".into(),
                    max_width: self.max_width,
                    document: UiDocument::new(vec![
                        Block::Hero {
                            eyebrow: Some("ASSISTANTS · REUSABLE LISTVIEW".into()),
                            title: "agents".into(),
                            subtitle: Some("Agents receive structured Panel Context automatically.".into()),
                        },
                        Block::ListView(vm),
                    ]),
                    actions: vec![
                        PanelAction::new("list.open", "Open Session")
                            .shortcut("↵")
                            .tone(Tone::Primary)
                            .description("Focus selected agent session"),
                        PanelAction::new("list.filter", "Filter")
                            .shortcut("/")
                            .description("Filter sessions by @status or @model"),
                    ],
                    sql_queries: vec![SqlQuery {
                        name: "list_agent_sessions".into(),
                        sql: "SELECT id, title, model, status FROM agent_sessions ORDER BY updated_at DESC;".into(),
                        rows_returned: store.agent_sessions.len(),
                    }],
                    supports_local_undo: false,
                    is_editable: false,
                }
            }
            PanelState::AgentConversation { session_id } => {
                let session = store.agent_sessions.iter().find(|s| s.id == *session_id);
                match session {
                    Some(s) => PanelView {
                        id: self.id,
                        key: self.key.clone(),
                        kind_label: "Agent Session".into(),
                        eyebrow: "SESSION".into(),
                        title: s.title.clone(),
                        about: s.summary.clone(),
                        max_width: self.max_width,
                        document: UiDocument::new(vec![
                            Block::Hero {
                                eyebrow: Some(format!("AGENT · {}", s.model.to_uppercase())),
                                title: s.title.clone(),
                                subtitle: Some(s.summary.clone()),
                            },
                            Block::MetaGrid(vec![
                                MetaEntry {
                                    key: "CONTEXT".into(),
                                    value: s.attached_context.clone(),
                                    link: None,
                                },
                                MetaEntry {
                                    key: "STATUS".into(),
                                    value: s.status.clone(),
                                    link: None,
                                },
                            ]),
                            Block::Divider {
                                label: Some("TRANSCRIPT".into()),
                            },
                            Block::Timeline(s.turns.clone()),
                        ]),
                        actions: vec![PanelAction::new("agent.ask_followup", "Run Live Audit")
                            .shortcut("r")
                            .tone(Tone::Primary)
                            .description("Ask the agent to audit current workspace invariants")],
                        sql_queries: vec![SqlQuery {
                            name: "load_agent_turns".into(),
                            sql: format!("SELECT author, body, created_at FROM agent_turns WHERE session_id = '{}';", s.id),
                            rows_returned: s.turns.len(),
                        }],
                        supports_local_undo: false,
                        is_editable: false,
                    },
                    None => PanelView {
                        id: self.id,
                        key: self.key.clone(),
                        kind_label: "Agent Session".into(),
                        eyebrow: "SESSION".into(),
                        title: "Session not found".into(),
                        about: "Missing agent session".into(),
                        max_width: self.max_width,
                        document: UiDocument::default(),
                        actions: Vec::new(),
                        sql_queries: Vec::new(),
                        supports_local_undo: false,
                        is_editable: false,
                    },
                }
            }
        }
    }
}

fn step_index(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let next = current as isize + delta;
    next.clamp(0, (len - 1) as isize) as usize
}
