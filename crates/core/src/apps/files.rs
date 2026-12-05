//! Production Files Browser & Universal File Viewer panels:
//! - `files.dir`: directory `ListView` with breadcrumbs, `⌘G` Go To completion, sort/hidden
//!   toggles, marks, Files clipboard, safe ops, live watching, and Pick Mode.
//! - `files.card`: file metadata + shared `Brick::FileViewer` for Text/Code/Markdown, Images,
//!   PDF, Video/Audio, Archive peek, Picker preview, and Mail attachments.

use crate::effects::Effect;
use crate::files_model::{
    FileCardAttachmentMeta, FileCardData, FileEntry, FileSort, FileViewerContent,
    FileViewerModel, FilesClipboard, FilesClipboardOp, FilesOpKind, PathBarMode, PathBarModel,
    PickerErrand, ViewerFitMode, display_basename, display_crumbs, display_join, fmt_file_size,
    is_display_root, normalize_display_path, sort_file_entries,
};
use crate::listview::{FilterTagDef, ListRow, ListState, filter_mentions_tag};
use crate::panel::{PanelAction, PanelKey, PanelView, PanelWidth};
use crate::ui::{Brick, InlineStat, MetaEntry, NavTarget, Tone, UiDocument};

use super::{ActionOutcome, DemoStore, PanelInstance, PanelState};

/// Parses a `files.dir` `PanelKey.arg`: either `"pick:<asker_id>:<dir>"` or `"<dir>"`.
pub fn parse_files_dir_arg(arg: &str) -> (String, Option<u64>) {
    if let Some(rest) = arg.strip_prefix("pick:")
        && let Some((id_str, dir_part)) = rest.split_once(':')
        && let Ok(asker_id) = id_str.parse::<u64>()
    {
        let dir = normalize_display_path(dir_part).unwrap_or_else(|| "~".into());
        return (dir, Some(asker_id));
    }
    let dir = normalize_display_path(arg).unwrap_or_else(|| "~".into());
    (dir, None)
}

/// Formats a `files.dir` `PanelKey.arg` preserving Pick Mode when present.
pub fn format_files_dir_arg(dir: &str, pick_asker_id: Option<u64>) -> String {
    match pick_asker_id {
        Some(id) => format!("pick:{id}:{dir}"),
        None => dir.to_string(),
    }
}

/// Parses a `files.card` `PanelKey.arg`:
/// - `"att:<real_path>"` -> `(arg, None, true)`
/// - `"pick:<asker_id>:<display_path>"` -> `(display_path, Some(asker_id), false)`
/// - `"<display_path>"` -> `(display_path, None, false)`
pub fn parse_files_card_arg(arg: &str) -> (String, Option<u64>, bool) {
    if arg.starts_with("att:") {
        return (arg.to_string(), None, true);
    }
    if let Some(rest) = arg.strip_prefix("pick:")
        && let Some((id_str, path_part)) = rest.split_once(':')
        && let Ok(asker_id) = id_str.parse::<u64>()
    {
        let path = normalize_display_path(path_part).unwrap_or_else(|| path_part.to_string());
        return (path, Some(asker_id), false);
    }
    let path = normalize_display_path(arg).unwrap_or_else(|| arg.to_string());
    (path, None, false)
}

pub fn format_files_card_arg(path: &str, pick_asker_id: Option<u64>) -> String {
    match pick_asker_id {
        Some(id) => format!("pick:{id}:{path}"),
        None => path.to_string(),
    }
}

pub(super) fn from_key(key: &PanelKey, _store: &DemoStore) -> (PanelWidth, PanelState) {
    match key.kind.as_str() {
        "files.dir" => {
            let (dir_path, pick_asker_id) = parse_files_dir_arg(&key.arg);
            let mut list = ListState::new(
                "files_dir",
                "Filter (@dir @hidden @kind: @size> @modified>=)",
            )
            .with_columns(vec!["NAME".into(), "SIZE".into(), "MODIFIED".into()]);
            list.cursor_key = None;
            (
                PanelWidth::new(5),
                PanelState::FilesDir {
                    dir_path,
                    list,
                    sort: FileSort::NameAsc,
                    show_hidden: false,
                    path_bar: PathBarMode::Breadcrumbs,
                    status_message: None,
                    status_is_error: false,
                    pick_asker_id,
                    pick_errand: None,
                    request_seq: 0,
                    path_bar_seq: 0,
                    loaded_rev: 0,
                    is_preview_child: false,
                },
            )
        }
        _ => {
            let (path, pick_asker_id, is_attachment) = parse_files_card_arg(&key.arg);
            (
                PanelWidth::new(6),
                PanelState::FilesCard {
                    path,
                    attachment: is_attachment.then(|| FileCardAttachmentMeta {
                        filename: String::new(),
                        mime_type: String::new(),
                        size_bytes: 0,
                        message_id: None,
                        draft_id: None,
                    }),
                    raw_markdown: false,
                    fit_mode: ViewerFitMode::FitPage,
                    current_page: 0,
                    pdf_scroll_seq: 0,
                    path_bar: PathBarMode::Breadcrumbs,
                    status_message: None,
                    status_is_error: false,
                    pick_asker_id,
                    pick_errand: None,
                    playing: false,
                    position_ms: 0,
                    duration_ms: None,
                    aspect_ratio: None,
                    media_error: None,
                    copy_progress: None,
                    request_seq: 0,
                    loaded_rev: 0,
                },
            )
        }
    }
}

pub(super) fn panel_title(state: &PanelState, store: &DemoStore) -> String {
    match state {
        PanelState::FilesDir {
            dir_path,
            pick_errand,
            pick_asker_id,
            ..
        } => {
            let base = if dir_path == "~" {
                "Files".to_string()
            } else {
                display_basename(dir_path).to_string()
            };
            if let Some(errand) = pick_errand {
                format!("{} · {base}", errand.verb_label)
            } else if pick_asker_id.is_some() {
                format!("Pick · {base}")
            } else {
                base
            }
        }
        PanelState::FilesCard {
            path, attachment, ..
        } => {
            if let Some(att) = attachment
                && !att.filename.is_empty()
            {
                return att.filename.clone();
            }
            if let Some(card) = store.files.cards.get(path)
                && let Some(ref e) = card.entry
                && !e.name.is_empty()
            {
                return e.name.clone();
            }
            let raw = path.strip_prefix("att:").unwrap_or(path);
            display_basename(raw).to_string()
        }
        _ => "Files".into(),
    }
}

pub fn files_filter_tags() -> Vec<FilterTagDef> {
    vec![
        FilterTagDef::boolean("dir", "Directories only"),
        FilterTagDef::switch("hidden", "Include dot-files"),
        FilterTagDef::valued(
            "kind",
            "File kind",
            vec![
                "image".into(),
                "text".into(),
                "pdf".into(),
                "video".into(),
                "audio".into(),
                "archive".into(),
                "other".into(),
            ],
        ),
        FilterTagDef::numeric("size", "File size (e.g. >1mb, <=500kb)"),
        FilterTagDef::date("modified", "Modified date (dd.mm.yyyy or yyyy-mm-dd)"),
    ]
}

pub(crate) fn dir_list_source(
    dir_path: &str,
    sort: FileSort,
    show_hidden: bool,
    filter_text: &str,
    pick_asker_id: Option<u64>,
    store: &DemoStore,
) -> (Vec<ListRow>, Vec<FilterTagDef>) {
    let tags = files_filter_tags();
    let include_hidden = show_hidden || filter_mentions_tag(filter_text, "hidden");
    let has_plain_terms = filter_text
        .split_whitespace()
        .any(|tok| !tok.starts_with('@'));

    let mut entries: Vec<FileEntry> = store
        .files
        .dirs
        .get(dir_path)
        .map(|l| l.entries.clone())
        .unwrap_or_default();

    if !include_hidden {
        entries.retain(|e| !e.hidden);
    }
    sort_file_entries(&mut entries, sort);

    let rows = entries
        .into_iter()
        .map(|e| {
            let size_cell = if e.is_dir {
                "—".to_string()
            } else {
                fmt_file_size(e.size_bytes)
            };
            let target = if e.is_dir {
                NavTarget::new(
                    "files.dir",
                    format_files_dir_arg(&e.path, pick_asker_id),
                    e.name.clone(),
                )
            } else {
                NavTarget::new(
                    "files.card",
                    format_files_card_arg(&e.path, pick_asker_id),
                    e.name.clone(),
                )
            };
            let mut row = ListRow::new(e.path.clone(), e.display_name())
                .meta(if e.is_dir {
                    e.modified_label.clone()
                } else {
                    format!("{size_cell} · {}", e.modified_label)
                })
                .cells(vec![
                    e.display_name(),
                    size_cell,
                    e.modified_label.clone(),
                ])
                .target(target)
                .with_bool_tag("dir", e.is_dir)
                .with_field_tag("kind", e.kind.as_str())
                .with_date_tag("modified", e.modified_ymd)
                .server_ordered(!has_plain_terms);
            if !e.is_dir {
                row = row.with_numeric_tag("size", e.size_bytes as i64);
            }
            if e.broken_symlink {
                row = row.badge("broken", Tone::Alert);
            } else if e.is_symlink {
                row = row.badge("link", Tone::Neutral);
            }
            row
        })
        .collect();

    (rows, tags)
}

pub(super) fn render(panel: &PanelInstance, store: &DemoStore) -> PanelView {
    match &panel.state {
        PanelState::FilesDir {
            dir_path,
            list,
            sort,
            show_hidden,
            path_bar,
            status_message,
            status_is_error,
            pick_asker_id,
            pick_errand,
            is_preview_child,
            ..
        } => render_dir(
            panel,
            store,
            dir_path,
            list,
            *sort,
            *show_hidden,
            path_bar,
            status_message.as_deref(),
            *status_is_error,
            *pick_asker_id,
            pick_errand.as_ref(),
            *is_preview_child,
        ),
        PanelState::FilesCard {
            path,
            attachment,
            raw_markdown,
            fit_mode,
            current_page,
            pdf_scroll_seq,
            path_bar,
            status_message,
            status_is_error,
            pick_asker_id,
            pick_errand,
            playing,
            position_ms,
            duration_ms,
            aspect_ratio,
            media_error,
            copy_progress,
            ..
        } => render_card(
            panel,
            store,
            path,
            attachment.as_ref(),
            *raw_markdown,
            *fit_mode,
            *current_page,
            *pdf_scroll_seq,
            path_bar,
            status_message.as_deref(),
            *status_is_error,
            *pick_asker_id,
            pick_errand.as_ref(),
            *playing,
            *position_ms,
            *duration_ms,
            *aspect_ratio,
            media_error.as_deref(),
            copy_progress.as_deref(),
        ),
        _ => super::empty_panel_view(panel, "Files"),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_dir(
    panel: &PanelInstance,
    store: &DemoStore,
    dir_path: &str,
    list: &ListState,
    sort: FileSort,
    show_hidden: bool,
    path_bar: &PathBarMode,
    status_message: Option<&str>,
    status_is_error: bool,
    pick_asker_id: Option<u64>,
    pick_errand: Option<&PickerErrand>,
    is_preview_child: bool,
) -> PanelView {
    let listing = store.files.dirs.get(dir_path);
    let (rows, tags) = dir_list_source(
        dir_path,
        sort,
        show_hidden,
        &list.filter_text,
        pick_asker_id,
        store,
    );
    let mut projected = list.project(&rows, &tags);
    projected.column_weights = vec![60, 18, 22];

    let title = panel_title(&panel.state, store);
    let is_loading = listing.is_none() || listing.is_some_and(|l| l.loading);
    let perm_required = listing.is_some_and(|l| l.storage_permission_required);
    let listing_err = listing.and_then(|l| l.error.as_deref());

    let effective_status = status_message
        .map(|m| (m.to_string(), status_is_error))
        .or_else(|| listing_err.map(|e| (e.to_string(), true)))
        .or_else(|| is_loading.then(|| ("Loading…".to_string(), false)))
        .or_else(|| {
            if pick_asker_id.is_some() && pick_errand.is_none() {
                Some(("Open this picker from the panel that asked for it".into(), true))
            } else {
                None
            }
        });

    let mut stats = vec![InlineStat {
        label: if projected.matched_count == 1 {
            "item".into()
        } else {
            "items".into()
        },
        value: projected.matched_count.to_string(),
        tone: Tone::Neutral,
    }];
    if let Some(clip) = &store.files.clipboard {
        let verb = match clip.op {
            FilesClipboardOp::Copy => "copying",
            FilesClipboardOp::Move => "moving",
        };
        stats.push(InlineStat {
            label: verb.into(),
            value: clip.paths.len().to_string(),
            tone: Tone::Strong,
        });
    }

    let mut bricks = vec![
        Brick::Header {
            eyebrow: None,
            title: title.clone(),
            stats,
        },
        Brick::PathBar(PathBarModel {
            panel_id: panel.id.0,
            crumbs: display_crumbs(dir_path, 4),
            sort_label: Some(sort.label().into()),
            hidden_shown: show_hidden || filter_mentions_tag(&list.filter_text, "hidden"),
            mode: path_bar.clone(),
            status_message: effective_status.as_ref().map(|(m, _)| m.clone()),
            status_is_error: effective_status.as_ref().is_some_and(|(_, err)| *err),
            permission_required: perm_required,
        }),
    ];

    if projected.rows.is_empty() && !is_loading && !perm_required && listing_err.is_none() {
        let msg = if list.filter_text.trim().is_empty() {
            "Nothing here."
        } else {
            "Nothing under this filter."
        };
        bricks.push(Brick::ListView(projected));
        bricks.push(Brick::Text(vec![crate::ui::TextRunBlock {
            kind: crate::ui::TextKind::Callout(Tone::Neutral),
            content: msg.into(),
        }]));
    } else {
        bricks.push(Brick::ListView(projected));
    }

    let marked_count = list.live_marked_count(&rows);
    let has_cursor = !rows.is_empty();
    let is_pick = pick_asker_id.is_some();

    let mut actions = Vec::new();
    if is_pick {
        if let Some(errand) = pick_errand {
            let label = if marked_count > 1 {
                format!("{} {marked_count}", errand.verb_label)
            } else {
                errand.verb_label.clone()
            };
            actions.push(
                PanelAction::new("files.pick_choose", label)
                    .shortcut("a")
                    .preview_shortcut("⇧a")
                    .tone(Tone::Strong)
                    .enabled(marked_count > 0 || has_cursor),
            );
        }
        actions.push(PanelAction::new("files.goto", "Go to").shortcut("⌘g"));
        actions.push(PanelAction::new("files.sort", sort.label()).shortcut("s"));
        actions.push(
            PanelAction::new(
                "files.toggle_hidden",
                if show_hidden { "Hide dotfiles" } else { "Dotfiles" },
            )
            .shortcut("."),
        );
    } else {
        actions.push(PanelAction::new("files.new_dir", "New dir").shortcut("n"));
        actions.push(PanelAction::new("files.goto", "Go to").shortcut("⌘g"));
        actions.push(PanelAction::new("files.sort", sort.label()).shortcut("s"));
        actions.push(
            PanelAction::new(
                "files.toggle_hidden",
                if show_hidden { "Hide dotfiles" } else { "Dotfiles" },
            )
            .shortcut("."),
        );

        if let Some(clip) = &store.files.clipboard {
            let label = match (clip.op, clip.paths.len()) {
                (FilesClipboardOp::Copy, 1) => "Copy here".into(),
                (FilesClipboardOp::Copy, n) => format!("Copy {n} here"),
                (FilesClipboardOp::Move, 1) => "Move here".into(),
                (FilesClipboardOp::Move, n) => format!("Move {n} here"),
            };
            actions.push(
                PanelAction::new("files.paste_here", label)
                    .shortcut("v")
                    .tone(Tone::Strong),
            );
        }

        let acts_on_dir_object = marked_count == 0 && is_preview_child && !is_display_root(dir_path);
        if marked_count > 0 || acts_on_dir_object {
            let n = marked_count;
            let count_lbl = |verb: &str| {
                if n > 1 {
                    format!("{verb} {n}")
                } else {
                    verb.to_string()
                }
            };
            actions.push(
                PanelAction::new("files.copy", count_lbl("Copy"))
                    .shortcut("p")
                    .preview_shortcut("⇧p"),
            );
            actions.push(
                PanelAction::new("files.move", count_lbl("Move"))
                    .shortcut("m")
                    .preview_shortcut("⇧m"),
            );
            if n <= 1 {
                actions.push(
                    PanelAction::new("files.rename", "Rename")
                        .shortcut("r")
                        .preview_shortcut("⇧r"),
                );
            }
            actions.push(
                PanelAction::new("files.delete", count_lbl("Delete"))
                    .shortcut("d")
                    .preview_shortcut("⇧d")
                    .tone(Tone::Alert),
            );
            actions.push(
                PanelAction::new(
                    "files.copy_path",
                    if n > 1 {
                        format!("Copy {n} paths")
                    } else {
                        "Copy path".into()
                    },
                )
                .shortcut("c")
                .preview_shortcut("⇧c"),
            );
        }
    }

    let real_path = listing
        .map(|l| l.real_path.as_str())
        .unwrap_or(dir_path);
    let about = format!(
        "Directory {dir_path} ({real_path}) · {} items · sort {}",
        rows.len(),
        sort.label()
    );

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: "Files".into(),
        eyebrow: "FILES".into(),
        title,
        about,
        max_width: panel.max_width,
        document: UiDocument::new(bricks),
        actions,
        sql_queries: Vec::new(),
        supports_local_undo: !is_pick && store.files.undo.can_undo,
        is_editable: !matches!(path_bar, PathBarMode::Breadcrumbs),
        custom_panel_generation: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_card(
    panel: &PanelInstance,
    store: &DemoStore,
    path: &str,
    attachment: Option<&FileCardAttachmentMeta>,
    raw_markdown: bool,
    fit_mode: ViewerFitMode,
    current_page: usize,
    pdf_scroll_seq: u64,
    path_bar: &PathBarMode,
    status_message: Option<&str>,
    status_is_error: bool,
    pick_asker_id: Option<u64>,
    pick_errand: Option<&PickerErrand>,
    playing: bool,
    position_ms: u64,
    duration_ms: Option<u64>,
    aspect_ratio: Option<(u32, u32)>,
    media_error: Option<&str>,
    copy_progress: Option<&str>,
) -> PanelView {
    let card_opt: Option<&FileCardData> = store.files.cards.get(path);
    let title = panel_title(&panel.state, store);
    let is_attachment = attachment.is_some();
    let is_pick = pick_asker_id.is_some();

    let mut stats = Vec::new();
    let mut meta_entries = Vec::new();

    if let Some(card) = card_opt {
        if let Some(ref e) = card.entry {
            stats.push(InlineStat {
                label: e.kind.label().to_lowercase(),
                value: fmt_file_size(e.size_bytes),
                tone: Tone::Neutral,
            });
            if !e.modified_label.is_empty() && e.modified_label != "—" {
                stats.push(InlineStat {
                    label: "modified".into(),
                    value: e.modified_label.clone(),
                    tone: Tone::Neutral,
                });
            }
            if is_attachment {
                meta_entries.push(MetaEntry {
                    key: "Source".into(),
                    value: "Mail attachment".into(),
                    link: None,
                });
                meta_entries.push(MetaEntry {
                    key: "Type".into(),
                    value: card.mime_type.clone(),
                    link: None,
                });
            } else {
                meta_entries.push(MetaEntry {
                    key: "Path".into(),
                    value: card.real_path.clone(),
                    link: None,
                });
            }
            if let Some(ref target) = e.symlink_target {
                meta_entries.push(MetaEntry {
                    key: "Symlink".into(),
                    value: if e.broken_symlink {
                        format!("→ {target} (broken target)")
                    } else {
                        format!("→ {target}")
                    },
                    link: None,
                });
            }
        } else {
            meta_entries.push(MetaEntry {
                key: "Path".into(),
                value: card.real_path.clone(),
                link: None,
            });
        }
    } else {
        meta_entries.push(MetaEntry {
            key: "Path".into(),
            value: path.strip_prefix("att:").unwrap_or(path).to_string(),
            link: None,
        });
    }

    let mut bricks = vec![Brick::Header {
        eyebrow: None,
        title: title.clone(),
        stats,
    }];

    // Only show PathBar on a card when an inline prompt (Rename / Delete confirm) or status is active.
    if !matches!(path_bar, PathBarMode::Breadcrumbs) || status_message.is_some() {
        bricks.push(Brick::PathBar(PathBarModel {
            panel_id: panel.id.0,
            crumbs: Vec::new(),
            sort_label: None,
            hidden_shown: false,
            mode: path_bar.clone(),
            status_message: status_message.map(str::to_string),
            status_is_error,
            permission_required: false,
        }));
    }

    bricks.push(Brick::Meta(meta_entries));

    // Decide viewer brick vs Markdown RichDocument!
    let mut is_markdown = false;
    let mut is_media = false;

    if let Some(card) = card_opt {
        is_markdown = card.is_markdown;
        if card.is_markdown && !raw_markdown {
            if let Some(ref doc) = card.markdown_rich {
                bricks.push(Brick::RichDocument(doc.clone()));
            } else {
                bricks.push(Brick::FileViewer(FileViewerModel {
                    panel_id: panel.id.0,
                    source_path: path.to_string(),
                    is_attachment,
                    content: card.viewer.clone(),
                }));
            }
        } else {
            let content = match &card.viewer {
                FileViewerContent::Image {
                    local_path,
                    pixel_width,
                    pixel_height,
                    ..
                } => FileViewerContent::Image {
                    local_path: local_path.clone(),
                    pixel_width: *pixel_width,
                    pixel_height: *pixel_height,
                    fit_mode,
                },
                FileViewerContent::Pdf {
                    doc_id,
                    local_path,
                    page_count,
                    pages,
                    ..
                } => FileViewerContent::Pdf {
                    doc_id: *doc_id,
                    local_path: local_path.clone(),
                    page_count: *page_count,
                    pages: pages.clone(),
                    fit_mode,
                    current_page: current_page.min(page_count.saturating_sub(1)),
                    scroll_request_seq: pdf_scroll_seq,
                    copy_progress: copy_progress.map(str::to_string),
                },
                FileViewerContent::Media {
                    media_id,
                    local_path,
                    kind,
                    aspect_ratio: card_ar,
                    duration_ms: card_dur,
                    ..
                } => {
                    is_media = true;
                    FileViewerContent::Media {
                        media_id: *media_id,
                        local_path: local_path.clone(),
                        kind: *kind,
                        aspect_ratio: aspect_ratio.or(*card_ar),
                        playing,
                        position_ms,
                        duration_ms: duration_ms.or(*card_dur),
                        error: media_error.map(str::to_string),
                    }
                }
                other => other.clone(),
            };
            bricks.push(Brick::FileViewer(FileViewerModel {
                panel_id: panel.id.0,
                source_path: path.to_string(),
                is_attachment,
                content,
            }));
        }
    } else {
        bricks.push(Brick::FileViewer(FileViewerModel {
            panel_id: panel.id.0,
            source_path: path.to_string(),
            is_attachment,
            content: FileViewerContent::Loading {
                label: "Loading file…".into(),
            },
        }));
    }

    let file_exists = card_opt.is_some_and(|c| c.entry.is_some());
    let mut actions = Vec::new();

    if is_pick {
        if let Some(errand) = pick_errand {
            actions.push(
                PanelAction::new("files.pick_choose", errand.verb_label.clone())
                    .shortcut("a")
                    .preview_shortcut("⇧a")
                    .tone(Tone::Strong)
                    .enabled(file_exists),
            );
        }
    } else if is_attachment {
        actions.push(
            PanelAction::new("files.open", "Open")
                .shortcut("o")
                .preview_shortcut("⇧o")
                .enabled(file_exists),
        );
        actions.push(
            PanelAction::new("files.copy", "Copy")
                .shortcut("p")
                .preview_shortcut("⇧p")
                .enabled(file_exists),
        );
        actions.push(
            PanelAction::new("files.copy_path", "Copy path")
                .shortcut("c")
                .preview_shortcut("⇧c")
                .enabled(file_exists),
        );
    } else {
        actions.push(
            PanelAction::new("files.open", "Open")
                .shortcut("o")
                .preview_shortcut("⇧o")
                .enabled(file_exists),
        );
        actions.push(
            PanelAction::new("files.copy", "Copy")
                .shortcut("p")
                .preview_shortcut("⇧p")
                .enabled(file_exists),
        );
        actions.push(
            PanelAction::new("files.move", "Move")
                .shortcut("m")
                .preview_shortcut("⇧m")
                .enabled(file_exists),
        );
        actions.push(
            PanelAction::new("files.rename", "Rename")
                .shortcut("r")
                .preview_shortcut("⇧r")
                .enabled(file_exists),
        );
        actions.push(
            PanelAction::new("files.delete", "Delete")
                .shortcut("d")
                .preview_shortcut("⇧d")
                .tone(Tone::Alert)
                .enabled(file_exists),
        );
        actions.push(
            PanelAction::new("files.copy_path", "Copy path")
                .shortcut("c")
                .preview_shortcut("⇧c")
                .enabled(file_exists),
        );
    }

    if is_markdown {
        actions.push(
            PanelAction::new(
                "files.toggle_raw",
                if raw_markdown { "Rendered" } else { "Raw" },
            )
            .shortcut("v")
            .preview_shortcut("⇧v"),
        );
    }
    if is_media {
        actions.push(
            PanelAction::new(
                "files.media_toggle",
                if playing { "Pause" } else { "Play" },
            )
            .shortcut("y")
            .preview_shortcut("⇧y"),
        );
    }

    let about = if let Some(card) = card_opt {
        if let Some(ref e) = card.entry {
            format!(
                "File {} ({}) · {} · {}",
                card.display_path,
                card.real_path,
                e.kind.label(),
                fmt_file_size(e.size_bytes)
            )
        } else {
            format!("Missing file {}", card.display_path)
        }
    } else {
        format!("File {path}")
    };

    PanelView {
        id: panel.id,
        key: panel.key.clone(),
        kind_label: if is_attachment {
            "Attachment".into()
        } else {
            "File".into()
        },
        eyebrow: "FILES".into(),
        title,
        about,
        max_width: panel.max_width,
        document: UiDocument::new(bricks),
        actions,
        sql_queries: Vec::new(),
        supports_local_undo: !is_pick && !is_attachment && store.files.undo.can_undo,
        is_editable: !matches!(path_bar, PathBarMode::Breadcrumbs),
        custom_panel_generation: 0,
    }
}

/// Handles panel-local actions that do not need cross-panel ShellState coordination.
/// Actions that touch ShellState hierarchy (picker choose, media one-at-a-time, delete confirm
/// on parent, etc.) are intercepted first in `ShellState::run_panel_action`.
pub(super) fn run_action(
    panel: &mut PanelInstance,
    action_id: &str,
    store: &mut DemoStore,
) -> ActionOutcome {
    match &mut panel.state {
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
        } => {
            let (rows, _tags) = dir_list_source(
                dir_path,
                *sort,
                *show_hidden,
                &list.filter_text,
                *pick_asker_id,
                store,
            );
            let marked_keys: Vec<String> = rows
                .iter()
                .filter(|r| list.marks.contains(&r.key))
                .map(|r| r.key.clone())
                .collect();

            let is_pick = pick_asker_id.is_some();
            if is_pick
                && matches!(
                    action_id,
                    "files.new_dir"
                        | "files.rename"
                        | "files.copy"
                        | "files.move"
                        | "files.paste_here"
                        | "files.delete"
                )
            {
                return ActionOutcome::none();
            }
            match action_id {
                "files.sort" => {
                    *sort = sort.cycle();
                    ActionOutcome::none()
                }
                "files.toggle_hidden" => {
                    *show_hidden = !*show_hidden;
                    ActionOutcome::none()
                }
                "files.new_dir" => {
                    list.blur_filter();
                    *status_message = None;
                    *path_bar = if matches!(path_bar, PathBarMode::NewDir { .. }) {
                        PathBarMode::Breadcrumbs
                    } else {
                        PathBarMode::NewDir {
                            input: String::new(),
                        }
                    };
                    ActionOutcome::none()
                }
                "files.goto" => {
                    list.blur_filter();
                    *status_message = None;
                    if matches!(path_bar, PathBarMode::GoTo { .. }) {
                        *path_bar = PathBarMode::Breadcrumbs;
                        ActionOutcome::none()
                    } else {
                        let seed = if dir_path == "/" {
                            "/".to_string()
                        } else {
                            format!("{dir_path}/")
                        };
                        *path_bar_seq = path_bar_seq.wrapping_add(1).max(1);
                        let req_id = *path_bar_seq;
                        *path_bar = PathBarMode::GoTo {
                            input: seed.clone(),
                            completions: Vec::new(),
                            selected: 0,
                        };
                        ActionOutcome::none().with_effect(Effect::FilesCompletePath {
                            panel_id: panel.id.0,
                            request_id: req_id,
                            input: seed,
                        })
                    }
                }
                "files.rename" => {
                    let target = if marked_keys.len() == 1 {
                        Some(marked_keys[0].clone())
                    } else if marked_keys.is_empty()
                        && *is_preview_child
                        && !is_display_root(dir_path)
                    {
                        Some(dir_path.clone())
                    } else {
                        None
                    };
                    if let Some(t) = target {
                        list.blur_filter();
                        *status_message = None;
                        *path_bar = PathBarMode::Rename {
                            input: display_basename(&t).to_string(),
                            select_all_once: true,
                        };
                    }
                    ActionOutcome::none()
                }
                "files.copy" | "files.move" => {
                    let targets = if !marked_keys.is_empty() {
                        marked_keys
                    } else if *is_preview_child && !is_display_root(dir_path) {
                        vec![dir_path.clone()]
                    } else {
                        Vec::new()
                    };
                    if targets.is_empty() {
                        return ActionOutcome::none();
                    }
                    let op = if action_id == "files.copy" {
                        FilesClipboardOp::Copy
                    } else {
                        FilesClipboardOp::Move
                    };
                    let summary = if targets.len() == 1 {
                        format!(
                            "{} “{}” — navigate to destination and press Copy/Move here (V)",
                            if op == FilesClipboardOp::Copy { "Copied" } else { "Cut" },
                            display_basename(&targets[0])
                        )
                    } else {
                        format!(
                            "{} {} items — navigate to destination and press V",
                            if op == FilesClipboardOp::Copy { "Copied" } else { "Cut" },
                            targets.len()
                        )
                    };
                    store.files.clipboard = Some(FilesClipboard { op, paths: targets });
                    *status_message = Some(summary);
                    *status_is_error = false;
                    ActionOutcome::none()
                }
                "files.paste_here" => {
                    let Some(clip) = store.files.clipboard.clone() else {
                        return ActionOutcome::none();
                    };
                    if clip.paths.is_empty() {
                        return ActionOutcome::none();
                    }
                    *status_message = None;
                    let op = match clip.op {
                        FilesClipboardOp::Copy => FilesOpKind::Copy {
                            sources: clip.paths,
                            dest_dir: dir_path.clone(),
                        },
                        FilesClipboardOp::Move => FilesOpKind::Move {
                            sources: clip.paths,
                            dest_dir: dir_path.clone(),
                        },
                    };
                    ActionOutcome::none().with_effect(Effect::FilesRunOp {
                        origin_panel_id: panel.id.0,
                        origin_path: dir_path.clone(),
                        op,
                    })
                }
                "files.delete" => {
                    let targets = if !marked_keys.is_empty() {
                        marked_keys
                    } else if *is_preview_child && !is_display_root(dir_path) {
                        vec![dir_path.clone()]
                    } else {
                        Vec::new()
                    };
                    if targets.is_empty() {
                        return ActionOutcome::none();
                    }
                    if store.files.undo.trash_supported {
                        *status_message = None;
                        ActionOutcome::none().with_effect(Effect::FilesRunOp {
                            origin_panel_id: panel.id.0,
                            origin_path: dir_path.clone(),
                            op: FilesOpKind::Delete {
                                paths: targets,
                                confirmed_permanent: false,
                            },
                        })
                    } else {
                        let summary = if targets.len() == 1 {
                            format!(
                                "Permanently delete “{}”? This cannot be undone.",
                                display_basename(&targets[0])
                            )
                        } else {
                            format!(
                                "Permanently delete {} items? This cannot be undone.",
                                targets.len()
                            )
                        };
                        *status_message = None;
                        *path_bar = PathBarMode::ConfirmDelete {
                            paths: targets,
                            summary,
                        };
                        ActionOutcome::none()
                    }
                }
                "files.copy_path" => {
                    let targets = if !marked_keys.is_empty() {
                        marked_keys
                    } else if *is_preview_child && !is_display_root(dir_path) {
                        vec![dir_path.clone()]
                    } else {
                        Vec::new()
                    };
                    if targets.is_empty() {
                        return ActionOutcome::none();
                    }
                    let real_base = store
                        .files
                        .dirs
                        .get(dir_path)
                        .map(|l| l.real_path.as_str())
                        .unwrap_or("");
                    let resolved: Vec<String> = targets
                        .iter()
                        .map(|p| resolve_real_for_copy(p, dir_path, real_base, store))
                        .collect();
                    let label = if resolved.len() == 1 {
                        format!("Path · {}", display_basename(&targets[0]))
                    } else {
                        format!("{} paths", resolved.len())
                    };
                    ActionOutcome::none().with_effect(Effect::CopyToClipboard {
                        label,
                        text: resolved.join("\n"),
                    })
                }
                "files.request_permission" => {
                    ActionOutcome::none().with_effect(Effect::FilesRequestStoragePermission)
                }
                _ => ActionOutcome::none(),
            }
        }
        PanelState::FilesCard {
            path,
            attachment,
            raw_markdown,
            path_bar,
            status_message,
            status_is_error,
            pick_asker_id,
            ..
        } => {
            let is_attachment = attachment.is_some();
            let is_pick = pick_asker_id.is_some();
            if is_pick
                && matches!(
                    action_id,
                    "files.open" | "files.copy" | "files.move" | "files.rename" | "files.delete"
                )
            {
                return ActionOutcome::none();
            }
            let real_path = store
                .files
                .cards
                .get(path)
                .map(|c| c.real_path.clone())
                .unwrap_or_else(|| path.strip_prefix("att:").unwrap_or(path).to_string());
            let display_or_real = if is_attachment {
                real_path.clone()
            } else {
                path.clone()
            };

            let is_pick = pick_asker_id.is_some();
            if is_pick
                && matches!(
                    action_id,
                    "files.new_dir"
                        | "files.rename"
                        | "files.copy"
                        | "files.move"
                        | "files.paste_here"
                        | "files.delete"
                )
            {
                return ActionOutcome::none();
            }
            match action_id {
                "files.open" => ActionOutcome::none().with_effect(Effect::FilesOpenOs {
                    path: real_path,
                    is_attachment,
                }),
                "files.copy" => {
                    store.files.clipboard = Some(FilesClipboard {
                        op: FilesClipboardOp::Copy,
                        paths: vec![display_or_real],
                    });
                    *status_message = Some(format!(
                        "Copied “{}” — open a folder and press Copy here (V)",
                        display_basename(&real_path)
                    ));
                    *status_is_error = false;
                    ActionOutcome::none()
                }
                "files.move" if !is_attachment => {
                    store.files.clipboard = Some(FilesClipboard {
                        op: FilesClipboardOp::Move,
                        paths: vec![path.clone()],
                    });
                    *status_message = Some(format!(
                        "Cut “{}” — open a folder and press Move here (V)",
                        display_basename(path)
                    ));
                    *status_is_error = false;
                    ActionOutcome::none()
                }
                "files.rename" if !is_attachment => {
                    *status_message = None;
                    *path_bar = PathBarMode::Rename {
                        input: display_basename(path).to_string(),
                        select_all_once: true,
                    };
                    ActionOutcome::none()
                }
                "files.delete" if !is_attachment => {
                    if store.files.undo.trash_supported {
                        *status_message = None;
                        ActionOutcome::none().with_effect(Effect::FilesRunOp {
                            origin_panel_id: panel.id.0,
                            origin_path: path.clone(),
                            op: FilesOpKind::Delete {
                                paths: vec![path.clone()],
                                confirmed_permanent: false,
                            },
                        })
                    } else {
                        *status_message = None;
                        *path_bar = PathBarMode::ConfirmDelete {
                            paths: vec![path.clone()],
                            summary: format!(
                                "Permanently delete “{}”? This cannot be undone.",
                                display_basename(path)
                            ),
                        };
                        ActionOutcome::none()
                    }
                }
                "files.copy_path" => ActionOutcome::none().with_effect(Effect::CopyToClipboard {
                    label: format!("Path · {}", display_basename(&real_path)),
                    text: real_path,
                }),
                "files.toggle_raw" => {
                    *raw_markdown = !*raw_markdown;
                    ActionOutcome::none()
                }
                _ => ActionOutcome::none(),
            }
        }
        _ => ActionOutcome::none(),
    }
}

fn resolve_real_for_copy(
    display_path: &str,
    parent_display: &str,
    parent_real: &str,
    store: &DemoStore,
) -> String {
    if let Some(card) = store.files.cards.get(display_path) {
        return card.real_path.clone();
    }
    if display_path == parent_display && !parent_real.is_empty() {
        return parent_real.to_string();
    }
    if !parent_real.is_empty() {
        let base = display_basename(display_path);
        if display_join(parent_display, base) == display_path {
            if parent_real == "/" {
                return format!("/{base}");
            }
            return format!("{}/{base}", parent_real.trim_end_matches('/'));
        }
    }
    display_path.to_string()
}
