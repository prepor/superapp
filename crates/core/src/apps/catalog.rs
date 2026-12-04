//! Launcher catalog templates generated from `DemoStore`.

use crate::panel::{PanelKey, PanelWidth};

use super::store::DemoStore;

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
            subtitle: "Unified inbox · @in: @account: @unread @has:attachment @from:".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("mail.inbox", "archive"),
            title: "Mail · Archive".into(),
            kind_label: "Mail".into(),
            subtitle: "Archived threads across Gmail & Fastmail".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("mail.inbox", "sent"),
            title: "Mail · Sent".into(),
            kind_label: "Mail".into(),
            subtitle: "Sent mail across all connected accounts".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("mail.inbox", "drafts"),
            title: "Mail · Drafts".into(),
            kind_label: "Mail".into(),
            subtitle: "Server-synced unsent drafts".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("mail.inbox", "spam"),
            title: "Mail · Spam".into(),
            kind_label: "Mail".into(),
            subtitle: "Spam folder across Gmail & Fastmail".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("mail.inbox", "trash"),
            title: "Mail · Trash".into(),
            kind_label: "Mail".into(),
            subtitle: "Deleted threads · permanent delete available".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("mail.accounts", "all"),
            title: "Mail Accounts".into(),
            kind_label: "Mail".into(),
            subtitle: "Connect Gmail (OAuth2 PKCE) & Fastmail (JMAP API token)".into(),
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
        LaunchTemplate {
            key: PanelKey::new("system.history", "all"),
            title: "Navigation History".into(),
            kind_label: "System".into(),
            subtitle: "Timeline of opened, closed, and focused panels · @current @past @locus:".into(),
            default_width: PanelWidth::new(5),
        },
    ];

    if store.mail_live_mode {
        for t in store.mail.threads.iter().take(40) {
            items.push(LaunchTemplate {
                key: PanelKey::new("mail.thread", &t.id),
                title: t.subject.clone(),
                kind_label: "Thread".into(),
                subtitle: format!("{} · {} · {}", t.from_name, t.folder.title(), t.time_label),
                default_width: PanelWidth::new(6),
            });
        }
    } else {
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
