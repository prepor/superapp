//! In-memory seeded store and domain records for Superapp v2 (Mail, Agents, SQL Explorer).

use crate::agent_model::AgentHydration;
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
    pub time: String,
    pub tag: Option<String>,
    pub unread: bool,
    pub starred: bool,
    pub archived: bool,
    pub messages: Vec<MailMessage>,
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
    pub sql_tables: Vec<SqlTableData>,
    pub agent_sessions: Vec<AgentSessionData>,
    pub agents: AgentHydration,
    pub agents_live_mode: bool,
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
                    vec!["#2".into(), "tables".into(), "1 chain".into(), "main".into(), "4u + 7u + 5u".into()],
                    vec!["#3".into(), "effects".into(), "1 chain".into(), "main".into(), "5u + 5u".into()],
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
                    vec!["#02".into(), "MailSync".into(), "accounts".into(), "isolated".into(), "verified".into()],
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
            sql_tables,
            agent_sessions,
            agents: AgentHydration::default(),
            agents_live_mode: false,
        }
    }
}
