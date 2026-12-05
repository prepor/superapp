//! Launcher catalog templates generated from `DemoStore`.

use crate::custom_panel_model::custom_panel_kind;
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

/// Full launcher catalog for active search queries (searches all hydrated live mail threads).
pub fn launch_catalog_for_search(store: &DemoStore) -> Vec<LaunchTemplate> {
    build_launch_catalog(store, None, true)
}

/// Non-thread launcher catalog (static apps, enabled custom panels, SQL tables) so search can
/// stream directly over thousands of live mail threads without allocating non-matching templates.
pub fn launch_catalog_non_threads(store: &DemoStore) -> Vec<LaunchTemplate> {
    build_launch_catalog(store, Some(0), false)
}

pub fn launch_catalog(store: &DemoStore) -> Vec<LaunchTemplate> {
    build_launch_catalog(store, Some(40), true)
}

fn build_launch_catalog(
    store: &DemoStore,
    live_thread_limit: Option<usize>,
    include_threads: bool,
) -> Vec<LaunchTemplate> {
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
            key: PanelKey::new("calendar.grid", "default"),
            title: "Calendar".into(),
            kind_label: "Calendar".into(),
            subtitle: "Time-grid schedule (1–7 days / week) · @calendar: @with: @video @invited".into(),
            default_width: PanelWidth::new(8),
        },
        LaunchTemplate {
            key: PanelKey::new("calendar.agenda", "upcoming"),
            title: "Calendar · Agenda".into(),
            kind_label: "Calendar".into(),
            subtitle: "Date-grouped upcoming timeline · @calendar: @with: @video @invited".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("calendar.month", "current"),
            title: "Calendar · Month".into(),
            kind_label: "Calendar".into(),
            subtitle: "Monday-first 6-week calendar overview".into(),
            default_width: PanelWidth::new(7),
        },
        LaunchTemplate {
            key: PanelKey::new("calendar.draft", "new"),
            title: "New Event".into(),
            kind_label: "Calendar".into(),
            subtitle: "Create a Google Calendar event draft".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("calendar.sources", "all"),
            title: "Calendars".into(),
            kind_label: "Calendar".into(),
            subtitle: "Google calendars, access roles, visibility & sync status".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("mail.accounts", "all"),
            title: "Accounts".into(),
            kind_label: "Accounts".into(),
            subtitle: "Shared Google (Gmail & Calendar) and Fastmail (JMAP) connections".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("notes.list", "active"),
            title: "Notes".into(),
            kind_label: "Notes".into(),
            subtitle: "Plain-Markdown notes · @in:active @in:trash · instant FTS5 search".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("notes.new", ""),
            title: "New Note".into(),
            kind_label: "Notes".into(),
            subtitle: "Create an autosaved synced Markdown note".into(),
            default_width: PanelWidth::new(6),
        },
        LaunchTemplate {
            key: PanelKey::new("notes.list", "trash"),
            title: "Notes · Trash".into(),
            kind_label: "Notes".into(),
            subtitle: "Trashed notes · restore or delete forever".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("rss.articles", ""),
            title: "RSS".into(),
            kind_label: "RSS".into(),
            subtitle: "Oldest-first reading queue · @unseen @seen @feed: @author: @date:".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("rss.feeds", ""),
            title: "Feeds".into(),
            kind_label: "RSS".into(),
            subtitle: "Subscribed RSS, Atom & JSON feeds · add, refresh, import OPML".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("rss.add_feed", ""),
            title: "Add Feed".into(),
            kind_label: "RSS".into(),
            subtitle: "Subscribe to a feed URL or auto-discover from a website".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("rss.import", ""),
            title: "Import OPML".into(),
            kind_label: "RSS".into(),
            subtitle: "Import subscriptions from a local OPML file or pasted XML".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("files.dir", "~"),
            title: "Files".into(),
            kind_label: "Files".into(),
            subtitle: "Browse local files, PDFs, images, media · @dir @hidden @kind: @size> @modified>=".into(),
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
            subtitle: "Context-aware chats · @waiting @failed @model:".into(),
            default_width: PanelWidth::new(4),
        },
        LaunchTemplate {
            key: PanelKey::new("agent.session", "new"),
            title: "New Agent Chat".into(),
            kind_label: "Agent".into(),
            subtitle: "Start a fresh Claude Opus 5.5 chat (⇧⌘A attaches panel context)".into(),
            default_width: PanelWidth::new(6),
        },
        LaunchTemplate {
            key: PanelKey::new("agent.settings", "anthropic"),
            title: "Agent Settings".into(),
            kind_label: "Agent".into(),
            subtitle: "Anthropic API key (Keychain) & default Claude 5.5 model".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("mail.draft", "new"),
            title: "New Email Draft".into(),
            kind_label: "Compose".into(),
            subtitle: "Message composer with local undo".into(),
            default_width: PanelWidth::new(6),
        },
        LaunchTemplate {
            key: PanelKey::new("system.sync", "overview"),
            title: "Device Sync".into(),
            kind_label: "System".into(),
            subtitle: "E2EE multi-device sync · pair devices, rotate key, status".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("system.effects", "all"),
            title: "Effects".into(),
            kind_label: "System".into(),
            subtitle: "Isolated side-effect log · @mail @agent @clipboard @system @failed".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("system.history", "all"),
            title: "Navigation History".into(),
            kind_label: "System".into(),
            subtitle: "Timeline of opened, closed, and focused panels · @current @past @locus:".into(),
            default_width: PanelWidth::new(5),
        },
        LaunchTemplate {
            key: PanelKey::new("custom.panels", "all"),
            title: "Custom Panels".into(),
            kind_label: "Custom".into(),
            subtitle: "Agent-authored JS panels · @enabled @disabled @error @cap:".into(),
            default_width: PanelWidth::new(4),
        },
    ];

    if store.terminal_supported {
        items.push(LaunchTemplate {
            key: PanelKey::new("terminal.session", "new"),
            title: "New Terminal".into(),
            kind_label: "Terminal".into(),
            subtitle: "Local login shell in PTY · desktop only".into(),
            default_width: PanelWidth::new(6),
        });
    }

    // Surface all enabled launcher-visible agent-authored custom panels dynamically in ⌘K!
    for cp in &store.custom_panels.panels {
        if cp.enabled && cp.launcher_visible {
            let subtitle = if !cp.subtitle.is_empty() {
                cp.subtitle.clone()
            } else if !cp.description.is_empty() {
                cp.description.clone()
            } else {
                format!("Custom panel · custom.{} (v{})", cp.slug, cp.version)
            };
            items.push(LaunchTemplate {
                key: PanelKey::new(custom_panel_kind(&cp.slug), ""),
                title: cp.title.clone(),
                kind_label: if cp.kind_label.is_empty() {
                    "Custom".into()
                } else {
                    cp.kind_label.clone()
                },
                subtitle,
                default_width: PanelWidth::new(cp.default_width),
            });
        }
    }

    // Surface active notes in ⌘K Launcher (bounded in default view; all active notes when searching).
    let note_limit = if include_threads {
        live_thread_limit.unwrap_or(usize::MAX)
    } else {
        usize::MAX
    };
    for note in store.notes.active_notes.iter().take(note_limit) {
        let subtitle = if note.excerpt.is_empty() {
            format!("Note · {}", note.time_label)
        } else {
            format!("{} · {}", note.excerpt, note.time_label)
        };
        items.push(LaunchTemplate {
            key: PanelKey::new("notes.editor", &note.id),
            title: note.title.clone(),
            kind_label: "Note".into(),
            subtitle,
            default_width: PanelWidth::new(6),
        });
    }

    // Surface subscribed RSS feeds dynamically in ⌘K Launcher!
    for f in &store.rss.feeds {
        items.push(LaunchTemplate {
            key: PanelKey::new("rss.articles", format!("@unseen @feed_id:{}", f.id)),
            title: f.title.clone(),
            kind_label: "Feed".into(),
            subtitle: format!("{} unseen · {}", f.unseen_count, f.url),
            default_width: PanelWidth::new(5),
        });
    }

    if include_threads {
        if store.mail_live_mode {
            let iter = store.mail.threads.iter();
            let threads: Vec<_> = match live_thread_limit {
                Some(lim) => iter.take(lim).collect(),
                None => iter.collect(),
            };
            for t in threads {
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
    }
    for tbl in &store.sql_tables {
        if tbl.is_internal {
            continue;
        }
        let desc = if !tbl.summary.is_empty() {
            tbl.summary.as_str()
        } else {
            tbl.description.as_str()
        };
        let app_tag = if !tbl.app_id.is_empty() {
            tbl.app_id.as_str()
        } else {
            "sqlite"
        };
        let size_part = tbl
            .total_bytes()
            .map(|b| format!(" · {}", super::format_bytes(b)))
            .unwrap_or_default();
        items.push(LaunchTemplate {
            key: PanelKey::new("sql.query", &tbl.name),
            title: format!("SQL · {}", tbl.name),
            kind_label: "Table".into(),
            subtitle: format!(
                "{app_tag} · {} cols · {} rows{size_part} — {desc}",
                tbl.columns.len(),
                tbl.row_count
            ),
            default_width: PanelWidth::new(7),
        });
    }
    items
}
