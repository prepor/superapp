//! Converts `ShellState` into a single-pass, deduplicated `AppSnapshot` DTO.
//!
//! Renders each live `PanelView` at most once per snapshot and peeks (rather than
//! destructively draining) pending effects so failed JSON serialization never drops effects.

use std::collections::HashMap;

use superapp_core::{
    AutocompleteItem, Brick, Effect, ExistingMatch, FeedEntry, GlobalAlert, InlineStat,
    LauncherItem, ListViewModel, MetaEntry, NavEntry, NavTarget, OverlayMode, PanelAction,
    PanelContext, PanelId, PanelView, ProjectedRow, ShellState, SidebarHierarchyTab,
    SidebarViewInfo, SqlQuery, TextKind, TextRunBlock, Tone,
};

use crate::dto::{
    AppSnapshot, AutocompleteDto, BrickDto, EffectDto, ExistingMatchDto, FeedEntryDto,
    FooterSnapshotDto, GlobalAlertDto, InlineStatDto, LauncherItemDto, ListViewModelDto, LocusDto,
    MetaEntryDto, NavEntryDto, NavTargetDto, PanelActionDto, PanelContextDto, PanelViewDto,
    ProjectedRowDto, SidebarTabDto, SidebarViewInfoDto, SqlQueryDto, TextBlockDto,
};

fn tone_str(t: Tone) -> String {
    match t {
        Tone::Neutral => "neutral",
        Tone::Strong => "strong",
        Tone::Signal => "signal",
        Tone::Alert => "alert",
    }
    .into()
}

fn overlay_str(m: OverlayMode) -> String {
    match m {
        OverlayMode::None => "None",
        OverlayMode::Launcher => "Launcher",
        OverlayMode::History => "History",
        OverlayMode::ContextInspector => "ContextInspector",
        OverlayMode::Help => "Help",
    }
    .into()
}

fn convert_row(r: ProjectedRow) -> ProjectedRowDto {
    let (badge_label, badge_tone) = match r.badge {
        Some((lbl, t)) => (Some(lbl), Some(tone_str(t))),
        None => (None, None),
    };
    ProjectedRowDto {
        key: r.key,
        title: r.title,
        subtitle: r.subtitle,
        meta: r.meta,
        badge_label,
        badge_tone,
        unread: r.unread,
        starred: r.starred,
        checked: r.checked,
        cells: r.cells,
        has_target: r.target.is_some(),
        is_cursor: r.is_cursor,
        is_marked: r.is_marked,
        is_retained: r.is_retained,
    }
}

fn convert_listview(lv: ListViewModel) -> ListViewModelDto {
    ListViewModelDto {
        id: lv.id,
        placeholder: lv.placeholder,
        columns: lv.columns,
        filter_text: lv.filter_text,
        filter_focused: lv.filter_focused,
        filter_errors: lv.filter_errors,
        autocomplete: lv
            .autocomplete
            .into_iter()
            .map(|a: AutocompleteItem| AutocompleteDto {
                display: a.display,
                detail: a.detail,
                insert_text: a.insert_text,
            })
            .collect(),
        autocomplete_selected: lv.autocomplete_selected,
        total_count: lv.total_count,
        matched_count: lv.matched_count,
        marked_count: lv.marked_count,
        rows: lv.rows.into_iter().map(convert_row).collect(),
        hidden_marked: lv.hidden_marked.into_iter().map(convert_row).collect(),
        available_tags: lv.available_tags,
    }
}

fn convert_brick(b: Brick) -> BrickDto {
    match b {
        Brick::Header {
            eyebrow,
            title,
            stats,
        } => BrickDto::Header {
            eyebrow,
            title,
            stats: stats
                .into_iter()
                .map(|s: InlineStat| InlineStatDto {
                    label: s.label,
                    value: s.value,
                    tone: tone_str(s.tone),
                })
                .collect(),
        },
        Brick::ListView(lv) => BrickDto::ListView {
            model: convert_listview(lv),
        },
        Brick::Meta(entries) => BrickDto::Meta {
            entries: entries
                .into_iter()
                .map(|e: MetaEntry| MetaEntryDto {
                    key: e.key,
                    value: e.value,
                    link: e.link.map(|t: NavTarget| NavTargetDto {
                        kind: t.kind,
                        arg: t.arg,
                        label: t.label,
                    }),
                })
                .collect(),
        },
        Brick::Text(blocks) => BrickDto::Text {
            blocks: blocks
                .into_iter()
                .map(|blk: TextRunBlock| match blk.kind {
                    TextKind::Body => TextBlockDto {
                        kind: "body".into(),
                        language: None,
                        caption: None,
                        tone: None,
                        content: blk.content,
                    },
                    TextKind::Subheading => TextBlockDto {
                        kind: "subheading".into(),
                        language: None,
                        caption: None,
                        tone: None,
                        content: blk.content,
                    },
                    TextKind::Quote => TextBlockDto {
                        kind: "quote".into(),
                        language: None,
                        caption: None,
                        tone: None,
                        content: blk.content,
                    },
                    TextKind::Code { language, caption } => TextBlockDto {
                        kind: "code".into(),
                        language: Some(language),
                        caption,
                        tone: None,
                        content: blk.content,
                    },
                    TextKind::Callout(tone) => TextBlockDto {
                        kind: "callout".into(),
                        language: None,
                        caption: None,
                        tone: Some(tone_str(tone)),
                        content: blk.content,
                    },
                })
                .collect(),
        },
        Brick::Feed(entries) => BrickDto::Feed {
            entries: entries
                .into_iter()
                .map(|e: FeedEntry| FeedEntryDto {
                    id: e.id,
                    author: e.author,
                    role: e.role,
                    timestamp: e.timestamp,
                    body: e.body,
                    emphasized: e.emphasized,
                })
                .collect(),
        },
        Brick::Editor {
            label,
            content,
            placeholder,
            status,
            can_undo,
            can_redo,
        } => BrickDto::Editor {
            label,
            content,
            placeholder,
            status,
            can_undo,
            can_redo,
        },
    }
}

fn convert_action(a: &PanelAction) -> PanelActionDto {
    PanelActionDto {
        id: a.id.clone(),
        label: a.label.clone(),
        tone: tone_str(a.tone),
        enabled: a.enabled,
    }
}

fn convert_panel(v: PanelView) -> PanelViewDto {
    PanelViewDto {
        id: v.id.0,
        kind: v.key.kind,
        arg: v.key.arg,
        kind_label: v.kind_label,
        eyebrow: v.eyebrow,
        title: v.title,
        about: v.about,
        width_units: v.max_width.units(),
        supports_local_undo: v.supports_local_undo,
        is_editable: v.is_editable,
        bricks: v.document.bricks.into_iter().map(convert_brick).collect(),
    }
}

fn convert_sidebar_info(
    state: &ShellState,
    locus_idx: usize,
    s: SidebarViewInfo,
) -> SidebarViewInfoDto {
    let (left_parent_id, left_parent_title) = match s.left_parent {
        Some((pid, t)) => (Some(pid.0), Some(t)),
        None => (None, None),
    };
    let (right_child_id, right_child_title) = match s.right_child {
        Some((pid, t)) => (Some(pid.0), Some(t)),
        None => (None, None),
    };
    let sidebar_hierarchies = state
        .loci
        .get(locus_idx)
        .map(|l| l.sidebar.as_slice())
        .unwrap_or(&[]);
    SidebarViewInfoDto {
        active_panel: s.active_panel.0,
        active_hierarchy_id: s.active_hierarchy_id.0,
        is_focused: s.is_focused,
        left_parent_id,
        left_parent_title,
        right_child_id,
        right_child_title,
        depth_index: s.depth_index,
        depth_len: s.depth_len,
        tabs: s
            .tabs
            .into_iter()
            .map(|t: SidebarHierarchyTab| {
                let sh = sidebar_hierarchies.get(t.index);
                let active_pid = sh.and_then(|h| h.focused_panel());
                let lp_title = sh
                    .zip(active_pid)
                    .and_then(|(h, pid)| h.parent_of(pid))
                    .map(|pid| state.panel_title(pid));
                let rc_title = sh
                    .zip(active_pid)
                    .and_then(|(h, pid)| h.child_of(pid))
                    .map(|(cid, _)| state.panel_title(cid));
                SidebarTabDto {
                    id: t.id.0,
                    index: t.index,
                    label: t.label,
                    depth: t.depth,
                    is_active: t.is_active,
                    active_panel_id: active_pid.map(|p| p.0).unwrap_or(s.active_panel.0),
                    depth_index: sh.map(|h| h.focused_index).unwrap_or(0),
                    left_parent_title: lp_title,
                    right_child_title: rc_title,
                }
            })
            .collect(),
    }
}

fn convert_launcher_item(item: LauncherItem) -> LauncherItemDto {
    LauncherItemDto {
        kind: item.template.key.kind,
        arg: item.template.key.arg,
        title: item.template.title,
        kind_label: item.template.kind_label,
        subtitle: item.template.subtitle,
        existing: item.existing.map(|e: ExistingMatch| ExistingMatchDto {
            panel_id: e.panel_id.0,
            locus_id: e.locus_id.0,
            locus_index: e.locus_index,
            in_sidebar: e.in_sidebar,
            descendant_count: e.descendant_count,
        }),
    }
}

fn convert_context(c: PanelContext) -> PanelContextDto {
    let markdown = c.to_markdown();
    PanelContextDto {
        panel_id: c.panel_id.0,
        identity: c.key.display(),
        kind_label: c.kind_label,
        title: c.title,
        about: c.about,
        width_units: c.width_units,
        parent_title: c.parent.map(|p| p.title),
        child_title: c.child.as_ref().map(|ch| ch.title.clone()),
        child_is_preview: c.child.is_some_and(|ch| ch.is_preview),
        sql_queries: c
            .sql_queries
            .into_iter()
            .map(|q: SqlQuery| SqlQueryDto {
                name: q.name,
                sql: q.sql,
                rows_returned: q.rows_returned,
            })
            .collect(),
        markdown,
    }
}

fn convert_effect(e: &Effect) -> EffectDto {
    match e {
        Effect::CopyToClipboard { label, text } => EffectDto {
            kind: "copyToClipboard".into(),
            label: label.clone(),
            text: Some(text.clone()),
        },
        other => EffectDto {
            kind: other.kind_code().into(),
            label: other.summary(),
            text: None,
        },
    }
}

/// Builds an immutable `AppSnapshot` while rendering each referenced `PanelView` at most once.
/// Peeks pending effects without clearing them; callers clear them only after serialization succeeds.
pub fn build_snapshot(state: &ShellState, revision: u64, last_error: Option<String>) -> AppSnapshot {
    let pending_effects: Vec<EffectDto> = state
        .effects
        .peek_pending()
        .iter()
        .map(convert_effect)
        .collect();

    let focused_pid = state.focused_panel_id();
    let preview_pid = state.preview_panel_id();

    let mut focused_actions: Vec<PanelActionDto> = Vec::new();
    let mut preview_actions: Vec<PanelActionDto> = Vec::new();
    let mut panels: HashMap<String, PanelViewDto> = HashMap::new();
    let mut rendered_ids: HashMap<PanelId, ()> = HashMap::new();
    let mut loci: Vec<LocusDto> = Vec::with_capacity(state.loci.len());

    let mut ensure_panel = |pid: PanelId| {
        if rendered_ids.contains_key(&pid) {
            return;
        }
        if let Some(view) = state.panel_view(pid) {
            if Some(pid) == focused_pid {
                focused_actions = view.actions.iter().map(convert_action).collect();
            }
            if Some(pid) == preview_pid {
                preview_actions = view.actions.iter().map(convert_action).collect();
            }
            rendered_ids.insert(pid, ());
            panels.insert(pid.0.to_string(), convert_panel(view));
        }
    };

    for (idx, locus) in state.loci.iter().enumerate() {
        let main_panel_ids: Vec<u64> = locus.main.panels.iter().map(|p| p.0).collect();
        for &pid in &locus.main.panels {
            ensure_panel(pid);
        }

        // Always expose each Locus's active Sidebar panel (force_open = true) so slide-in
        // transitions and Overview miniatures never flash blank. For the active Locus, expose
        // every Sidebar hierarchy's active panel so right-rail VerticalPager scrolls at 120Hz.
        let sb_info = state
            .sidebar_view_info_for_locus(idx, true)
            .map(|info| {
                ensure_panel(info.active_panel);
                if idx == state.active_locus {
                    for sh in &locus.sidebar {
                        if let Some(pid) = sh.focused_panel() {
                            ensure_panel(pid);
                        }
                    }
                }
                convert_sidebar_info(state, idx, info)
            });

        loci.push(LocusDto {
            id: locus.id.0,
            index: idx,
            main_title: state.locus_main_title(idx),
            main_panel_ids,
            main_focused_index: locus.main.focused_index,
            main_preview_index: locus.main.preview_index(),
            sidebar_open: locus.sidebar_open,
            sidebar_count: locus.sidebar.len(),
            focus_in_sidebar: locus.is_focus_in_sidebar(),
            sidebar_info: sb_info,
        });
    }

    if let Some(pid) = focused_pid {
        ensure_panel(pid);
    }
    if let Some(pid) = preview_pid {
        ensure_panel(pid);
    }

    let footer = FooterSnapshotDto {
        focused_actions,
        has_preview: preview_pid.is_some(),
        preview_actions,
        global_alerts: state
            .global_alerts
            .iter()
            .map(|a: &GlobalAlert| GlobalAlertDto {
                id: a.id,
                message: a.message.clone(),
                tone: tone_str(a.tone),
                action_label: a.action_label.clone(),
            })
            .collect(),
    };

    let launcher_items = if state.overlay == OverlayMode::Launcher {
        state
            .launcher_results()
            .into_iter()
            .map(convert_launcher_item)
            .collect()
    } else {
        Vec::new()
    };

    let focused_context = if state.overlay == OverlayMode::ContextInspector {
        state.focused_context().map(convert_context)
    } else {
        None
    };

    let history_entries = state.history.entries();
    let history_count = history_entries.len();
    let history = if state.overlay == OverlayMode::History {
        history_entries
            .iter()
            .map(|e: &NavEntry| NavEntryDto {
                seq: e.seq,
                kind_label: e.kind.label().into(),
                locus_index: e.locus_index,
                panel_id: e.panel_id.0,
                title: e.title.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };

    AppSnapshot {
        revision,
        active_locus: state.active_locus,
        locus_mru: state.locus_mru.iter().map(|id| id.0).collect(),
        overview_open: state.overview_open,
        overlay: overlay_str(state.overlay),
        launcher_query: state.launcher_query.clone(),
        launcher_selected: state.launcher_selected,
        launcher_items,
        loci,
        panels,
        focused_panel_id: focused_pid.map(|p| p.0),
        preview_panel_id: preview_pid.map(|p| p.0),
        footer,
        focused_context,
        history,
        history_count,
        history_cursor: state.history.cursor(),
        can_nav_back: state.history.can_back(),
        can_nav_forward: state.history.can_forward(),
        effects_total: state.effects.records().len(),
        effects_failed: state.effects.failed_count(),
        pending_effects,
        last_error,
    }
}
