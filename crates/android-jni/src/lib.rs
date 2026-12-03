//! Android JNI bridge over the shared pure-Rust `superapp-core` engine.
//!
//! Exposes a stateless-looking JSON snapshot/command boundary (`dev.superapp.v2.CoreBridge`)
//! backed by a single persistent `ShellState` instance so 100% of Superapp v2's
//! domain logic, 6-brick UI IR, ListView filtering/marking, Loci, Sidebar hierarchies,
//! Overview structural moves, Local Undo, Nav History, and Isolated Effects run identically
//! on macOS desktop and Galaxy Fold 8 Android.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use jni::JNIEnv;
use jni::objects::{JClass, JString};
use jni::sys::jstring;
use serde::{Deserialize, Serialize};
use superapp_core::{
    AutocompleteItem, Brick, DropDestination, Effect, ExistingMatch, FeedEntry, FooterSnapshot,
    GlobalAlert, GlobalAlertAction, HierarchyId, InlineStat, LauncherItem, ListViewModel, LocusId,
    MetaEntry, NavEntry, NavTarget, OverlayMode, PanelAction, PanelContext, PanelId, PanelKey,
    PanelView, ProjectedRow, ShellState, SidebarHierarchyTab, SidebarViewInfo, SqlQuery, TextKind,
    TextRunBlock, Tone,
};

struct BridgeRuntime {
    state: ShellState,
    revision: u64,
}

static RUNTIME: OnceLock<Mutex<BridgeRuntime>> = OnceLock::new();

fn runtime() -> &'static Mutex<BridgeRuntime> {
    RUNTIME.get_or_init(|| {
        Mutex::new(BridgeRuntime {
            state: ShellState::demo(),
            revision: 1,
        })
    })
}

// =============================================================================
// Serialized Snapshot DTOs (consumed cleanly by Kotlin kotlinx.serialization)
// =============================================================================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSnapshot {
    pub revision: u64,
    pub active_locus: usize,
    pub locus_mru: Vec<u64>,
    pub overview_open: bool,
    pub overlay: String,
    pub launcher_query: String,
    pub launcher_selected: usize,
    pub launcher_items: Vec<LauncherItemDto>,
    pub loci: Vec<LocusDto>,
    pub panels: HashMap<String, PanelViewDto>,
    pub focused_panel_id: Option<u64>,
    pub preview_panel_id: Option<u64>,
    pub footer: FooterSnapshotDto,
    pub focused_context: Option<PanelContextDto>,
    pub history: Vec<NavEntryDto>,
    pub history_cursor: usize,
    pub can_nav_back: bool,
    pub can_nav_forward: bool,
    pub effects_total: usize,
    pub effects_failed: usize,
    pub pending_effects: Vec<EffectDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocusDto {
    pub id: u64,
    pub index: usize,
    pub main_title: String,
    pub main_panel_ids: Vec<u64>,
    pub main_focused_index: usize,
    pub main_preview_index: Option<usize>,
    pub sidebar_open: bool,
    pub sidebar_count: usize,
    pub focus_in_sidebar: bool,
    pub sidebar_info: Option<SidebarViewInfoDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarTabDto {
    pub id: u64,
    pub index: usize,
    pub label: String,
    pub depth: usize,
    pub is_active: bool,
    pub active_panel_id: u64,
    pub depth_index: usize,
    pub left_parent_title: Option<String>,
    pub right_child_title: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarViewInfoDto {
    pub active_panel: u64,
    pub active_hierarchy_id: u64,
    pub is_focused: bool,
    pub left_parent_id: Option<u64>,
    pub left_parent_title: Option<String>,
    pub right_child_id: Option<u64>,
    pub right_child_title: Option<String>,
    pub depth_index: usize,
    pub depth_len: usize,
    pub tabs: Vec<SidebarTabDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelViewDto {
    pub id: u64,
    pub kind: String,
    pub arg: String,
    pub kind_label: String,
    pub eyebrow: String,
    pub title: String,
    pub about: String,
    pub width_units: u8,
    pub supports_local_undo: bool,
    pub is_editable: bool,
    pub bricks: Vec<BrickDto>,
    pub actions: Vec<PanelActionDto>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum BrickDto {
    Header {
        eyebrow: Option<String>,
        title: String,
        stats: Vec<InlineStatDto>,
    },
    ListView {
        model: ListViewModelDto,
    },
    Meta {
        entries: Vec<MetaEntryDto>,
    },
    Text {
        blocks: Vec<TextBlockDto>,
    },
    Feed {
        entries: Vec<FeedEntryDto>,
    },
    Editor {
        label: String,
        content: String,
        placeholder: String,
        status: String,
        #[serde(rename = "canUndo")]
        can_undo: bool,
        #[serde(rename = "canRedo")]
        can_redo: bool,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineStatDto {
    pub label: String,
    pub value: String,
    pub tone: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NavTargetDto {
    pub kind: String,
    pub arg: String,
    pub label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaEntryDto {
    pub key: String,
    pub value: String,
    pub link: Option<NavTargetDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextBlockDto {
    pub kind: String,
    pub language: Option<String>,
    pub caption: Option<String>,
    pub tone: Option<String>,
    pub content: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedEntryDto {
    pub id: String,
    pub author: String,
    pub role: Option<String>,
    pub timestamp: String,
    pub body: String,
    pub emphasized: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutocompleteDto {
    pub display: String,
    pub detail: String,
    pub insert_text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedRowDto {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub meta: String,
    pub badge_label: Option<String>,
    pub badge_tone: Option<String>,
    pub unread: bool,
    pub starred: bool,
    pub checked: Option<bool>,
    pub cells: Vec<String>,
    pub has_target: bool,
    pub is_cursor: bool,
    pub is_marked: bool,
    pub is_retained: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListViewModelDto {
    pub id: String,
    pub placeholder: String,
    pub columns: Vec<String>,
    pub filter_text: String,
    pub filter_focused: bool,
    pub filter_errors: Vec<String>,
    pub autocomplete: Vec<AutocompleteDto>,
    pub autocomplete_selected: usize,
    pub total_count: usize,
    pub matched_count: usize,
    pub marked_count: usize,
    pub rows: Vec<ProjectedRowDto>,
    pub hidden_marked: Vec<ProjectedRowDto>,
    pub available_tags: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelActionDto {
    pub id: String,
    pub label: String,
    pub tone: String,
    pub enabled: bool,
    pub description: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalAlertDto {
    pub id: u64,
    pub message: String,
    pub tone: String,
    pub action_label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FooterSnapshotDto {
    pub focused_actions: Vec<PanelActionDto>,
    pub has_preview: bool,
    pub preview_actions: Vec<PanelActionDto>,
    pub global_alerts: Vec<GlobalAlertDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExistingMatchDto {
    pub panel_id: u64,
    pub locus_id: u64,
    pub locus_index: usize,
    pub in_sidebar: bool,
    pub descendant_count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LauncherItemDto {
    pub kind: String,
    pub arg: String,
    pub title: String,
    pub kind_label: String,
    pub subtitle: String,
    pub existing: Option<ExistingMatchDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlQueryDto {
    pub name: String,
    pub sql: String,
    pub rows_returned: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelContextDto {
    pub panel_id: u64,
    pub identity: String,
    pub kind_label: String,
    pub title: String,
    pub about: String,
    pub width_units: u8,
    pub parent_title: Option<String>,
    pub child_title: Option<String>,
    pub child_is_preview: bool,
    pub sql_queries: Vec<SqlQueryDto>,
    pub markdown: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NavEntryDto {
    pub seq: u64,
    pub kind_label: String,
    pub locus_index: usize,
    pub panel_id: u64,
    pub title: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectDto {
    pub kind: String,
    pub label: String,
    pub text: Option<String>,
}

// =============================================================================
// Command DTOs (sent from Kotlin UI -> Rust core)
// =============================================================================

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CoreCommand {
    #[serde(rename_all = "camelCase")]
    TapListRow {
        panel_id: u64,
        row_key: String,
        open_focused: bool,
    },
    #[serde(rename_all = "camelCase")]
    ToggleListMark {
        panel_id: u64,
        row_key: String,
    },
    #[serde(rename_all = "camelCase")]
    SetListFilter {
        panel_id: u64,
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    FocusListFilter {
        panel_id: u64,
        focused: bool,
    },
    #[serde(rename_all = "camelCase")]
    ClearListFilter {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    InsertListTag {
        panel_id: u64,
        tag: String,
    },
    #[serde(rename_all = "camelCase")]
    ApplyAutocomplete {
        panel_id: u64,
        index: usize,
    },
    #[serde(rename_all = "camelCase")]
    ClearListMarks {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    RunPanelAction {
        panel_id: u64,
        action_id: String,
    },
    #[serde(rename_all = "camelCase")]
    OpenNavTarget {
        panel_id: u64,
        kind: String,
        arg: String,
        label: String,
        as_preview: bool,
    },
    #[serde(rename_all = "camelCase")]
    FocusPanel {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    FocusMainIndex {
        index: usize,
    },
    FocusMainRegion,
    FocusSidebarRegion,
    ToggleSidebar,
    #[serde(rename_all = "camelCase")]
    SetSidebarOpen {
        open: bool,
    },
    #[serde(rename_all = "camelCase")]
    SelectSidebarHierarchy {
        index: usize,
    },
    SidebarBack,
    SidebarForward,
    #[serde(rename_all = "camelCase")]
    FocusSidebarDepth {
        index: usize,
    },
    MoveFocusedToSidebar,
    MoveSidebarToMain,
    ExtractFocusedToNewLocus,
    #[serde(rename_all = "camelCase")]
    ClosePanel {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    RelocatePanel {
        panel_id: u64,
        destination: String,
        target_locus_id: Option<u64>,
    },
    ToggleOverview,
    #[serde(rename_all = "camelCase")]
    SetOverviewOpen {
        open: bool,
    },
    #[serde(rename_all = "camelCase")]
    SwitchLocusIndex {
        index: usize,
    },
    #[serde(rename_all = "camelCase")]
    SwitchLocusById {
        locus_id: u64,
    },
    SwitchToRecentLocus,
    #[serde(rename_all = "camelCase")]
    StepActiveLocus {
        forward: bool,
    },
    #[serde(rename_all = "camelCase")]
    SetOverlay {
        mode: String,
    },
    #[serde(rename_all = "camelCase")]
    SetLauncherQuery {
        query: String,
    },
    #[serde(rename_all = "camelCase")]
    LaunchTemplate {
        kind: String,
        arg: String,
        destination: String,
    },
    #[serde(rename_all = "camelCase")]
    SwitchExistingPanel {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    MoveExistingToSidebar {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    ExtractExistingToNewLocus {
        panel_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    EditFocusedText {
        text: String,
    },
    LocalUndo,
    LocalRedo,
    CopyFocusedContext,
    NavBack,
    NavForward,
    #[serde(rename_all = "camelCase")]
    NavJumpTo {
        index: usize,
    },
    #[serde(rename_all = "camelCase")]
    TriggerGlobalAlert {
        alert_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    DismissGlobalAlert {
        alert_id: u64,
    },
    #[serde(rename_all = "camelCase")]
    OpenEffects {
        in_sidebar: bool,
    },
    SimulateSyncError,
}

// =============================================================================
// Snapshot Conversion Helpers
// =============================================================================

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

fn convert_action(a: PanelAction) -> PanelActionDto {
    PanelActionDto {
        id: a.id,
        label: a.label,
        tone: tone_str(a.tone),
        enabled: a.enabled,
        description: a.description,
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
        actions: v.actions.into_iter().map(convert_action).collect(),
    }
}

fn convert_sidebar_info(state: &ShellState, locus_idx: usize, s: SidebarViewInfo) -> SidebarViewInfoDto {
    let (left_parent_id, left_parent_title) = match s.left_parent {
        Some((pid, t)) => (Some(pid.0), Some(t)),
        None => (None, None),
    };
    let (right_child_id, right_child_title) = match s.right_child {
        Some((pid, t)) => (Some(pid.0), Some(t)),
        None => (None, None),
    };
    let sidebar_hierarchies = state.loci.get(locus_idx).map(|l| l.sidebar.as_slice()).unwrap_or(&[]);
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

fn convert_footer(f: FooterSnapshot) -> FooterSnapshotDto {
    FooterSnapshotDto {
        focused_actions: f.focused_actions.into_iter().map(convert_action).collect(),
        has_preview: f.has_preview,
        preview_actions: f.preview_actions.into_iter().map(convert_action).collect(),
        global_alerts: f
            .global_alerts
            .into_iter()
            .map(|a: GlobalAlert| GlobalAlertDto {
                id: a.id,
                message: a.message,
                tone: tone_str(a.tone),
                action_label: a.action_label,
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

fn convert_effect(e: Effect) -> EffectDto {
    match e {
        Effect::CopyToClipboard { label, text } => EffectDto {
            kind: "copyToClipboard".into(),
            label,
            text: Some(text),
        },
        other => EffectDto {
            kind: other.kind_code().into(),
            label: other.summary(),
            text: None,
        },
    }
}

fn build_snapshot(rt: &mut BridgeRuntime) -> AppSnapshot {
    let state = &mut rt.state;
    let pending_effects: Vec<EffectDto> = state
        .effects
        .drain_pending()
        .into_iter()
        .map(convert_effect)
        .collect();

    let mut panels: HashMap<String, PanelViewDto> = HashMap::new();
    let mut loci: Vec<LocusDto> = Vec::with_capacity(state.loci.len());

    for (idx, locus) in state.loci.iter().enumerate() {
        let main_panel_ids: Vec<u64> = locus.main.panels.iter().map(|p| p.0).collect();
        for &pid in &locus.main.panels {
            if let Some(view) = state.panel_view(pid) {
                panels.insert(pid.0.to_string(), convert_panel(view));
            }
        }
        // Always expose sidebar active panel (force_open = true) so Cover/Inner slide-in
        // animations and Overview thumbnails render live panels immediately with zero blank frames.
        // For the active Locus, also expose every sidebar hierarchy's active panel so vertical
        // paging along the right dots rail scrolls live panels at 120Hz with zero blank frames!
        let sb_info = state
            .sidebar_view_info_for_locus(idx, true)
            .map(|info| {
                if let Some(view) = state.panel_view(info.active_panel) {
                    panels.insert(info.active_panel.0.to_string(), convert_panel(view));
                }
                if idx == state.active_locus {
                    for sh in &locus.sidebar {
                        if let Some(pid) = sh.focused_panel()
                            && !panels.contains_key(&pid.0.to_string())
                            && let Some(view) = state.panel_view(pid)
                        {
                            panels.insert(pid.0.to_string(), convert_panel(view));
                        }
                    }
                }
                convert_sidebar_info(state, idx, info)
            });

        let main_preview_index = if locus.main.preview_active
            && locus.main.focused_index + 1 < locus.main.panels.len()
        {
            Some(locus.main.focused_index + 1)
        } else {
            None
        };

        let focus_in_sidebar = locus.sidebar_open
            && !locus.sidebar.is_empty()
            && (locus.focus_region == superapp_core::FocusRegion::Sidebar
                || locus.main.is_empty());

        loci.push(LocusDto {
            id: locus.id.0,
            index: idx,
            main_title: state.locus_main_title(idx),
            main_panel_ids,
            main_focused_index: locus.main.focused_index,
            main_preview_index,
            sidebar_open: locus.sidebar_open,
            sidebar_count: locus.sidebar.len(),
            focus_in_sidebar,
            sidebar_info: sb_info,
        });
    }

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

    let history = state
        .history
        .entries()
        .iter()
        .map(|e: &NavEntry| NavEntryDto {
            seq: e.seq,
            kind_label: e.kind.label().into(),
            locus_index: e.locus_index,
            panel_id: e.panel_id.0,
            title: e.title.clone(),
        })
        .collect();

    // Ensure unused import warning doesn't happen if GlobalAlertAction isn't directly named
    let _ = std::mem::size_of::<GlobalAlertAction>();

    AppSnapshot {
        revision: rt.revision,
        active_locus: state.active_locus,
        locus_mru: state.locus_mru.iter().map(|id| id.0).collect(),
        overview_open: state.overview_open,
        overlay: overlay_str(state.overlay),
        launcher_query: state.launcher_query.clone(),
        launcher_selected: state.launcher_selected,
        launcher_items,
        loci,
        panels,
        focused_panel_id: state.focused_panel_id().map(|p| p.0),
        preview_panel_id: state.preview_panel_id().map(|p| p.0),
        footer: convert_footer(state.footer_snapshot()),
        focused_context,
        history,
        history_cursor: state.history.cursor(),
        can_nav_back: state.history.can_back(),
        can_nav_forward: state.history.can_forward(),
        effects_total: state.effects.records().len(),
        effects_failed: state.effects.failed_count(),
        pending_effects,
    }
}

pub fn apply_command(state: &mut ShellState, cmd: CoreCommand) {
    match cmd {
        CoreCommand::TapListRow {
            panel_id,
            row_key,
            open_focused,
        } => {
            state.click_listview_row(PanelId(panel_id), &row_key, false, false, open_focused);
        }
        CoreCommand::ToggleListMark { panel_id, row_key } => {
            state.toggle_listview_mark_key(PanelId(panel_id), &row_key);
        }
        CoreCommand::SetListFilter { panel_id, text } => {
            state.set_list_filter_text(PanelId(panel_id), text);
        }
        CoreCommand::FocusListFilter { panel_id, focused } => {
            if focused {
                state.focus_list_filter(PanelId(panel_id));
            } else {
                state.blur_list_filter(PanelId(panel_id));
            }
        }
        CoreCommand::ClearListFilter { panel_id } => {
            state.list_filter_clear(PanelId(panel_id));
        }
        CoreCommand::InsertListTag { panel_id, tag } => {
            state.list_filter_insert_tag(PanelId(panel_id), &tag);
        }
        CoreCommand::ApplyAutocomplete { panel_id, index } => {
            state.list_autocomplete_accept(PanelId(panel_id), Some(index));
        }
        CoreCommand::ClearListMarks { panel_id } => {
            state.clear_marks_in_list(PanelId(panel_id));
        }
        CoreCommand::RunPanelAction {
            panel_id,
            action_id,
        } => {
            if action_id != "list.filter" {
                state.blur_all_list_filters(None);
            }
            state.run_panel_action(PanelId(panel_id), &action_id);
        }
        CoreCommand::OpenNavTarget {
            panel_id,
            kind,
            arg,
            label,
            as_preview,
        } => {
            state.open_child_from(PanelId(panel_id), NavTarget::new(kind, arg, label), as_preview);
        }
        CoreCommand::FocusPanel { panel_id } => {
            state.focus_panel(PanelId(panel_id));
        }
        CoreCommand::FocusMainIndex { index } => {
            if let Some(&pid) = state.current_locus().main.panels.get(index) {
                state.focus_panel(pid);
            }
        }
        CoreCommand::FocusMainRegion => {
            if let Some(pid) = state.current_locus().main.focused_panel() {
                state.focus_panel(pid);
            }
        }
        CoreCommand::FocusSidebarRegion => {
            state.focus_sidebar();
        }
        CoreCommand::ToggleSidebar => {
            state.toggle_sidebar();
        }
        CoreCommand::SetSidebarOpen { open } => {
            state.blur_all_list_filters(None);
            state.set_sidebar_open(open);
        }
        CoreCommand::SelectSidebarHierarchy { index } => {
            state.activate_sidebar_index(index);
        }
        CoreCommand::SidebarBack => {
            if let Some(info) = state.sidebar_view_info()
                && let Some((parent_id, _)) = info.left_parent
            {
                state.focus_panel(parent_id);
            }
        }
        CoreCommand::FocusSidebarDepth { index } => {
            state.focus_sidebar_depth(index);
        }
        CoreCommand::SidebarForward => {
            if let Some(info) = state.sidebar_view_info()
                && let Some((child_id, _)) = info.right_child
            {
                state.focus_panel(child_id);
            }
        }
        CoreCommand::MoveFocusedToSidebar => {
            if let Some(fid) = state.focused_panel_id() {
                state.move_panel_to_current_sidebar(fid);
            }
        }
        CoreCommand::MoveSidebarToMain => {
            if let Some(pid) = state
                .current_locus()
                .active_sidebar_hierarchy()
                .and_then(|h| h.panels.first().copied())
            {
                state.move_panel_to_current_main(pid);
            }
        }
        CoreCommand::ExtractFocusedToNewLocus => {
            if let Some(fid) = state.focused_panel_id() {
                state.extract_panel_to_new_locus(fid);
            }
        }
        CoreCommand::ClosePanel { panel_id } => {
            state.close_panel(PanelId(panel_id));
        }
        CoreCommand::RelocatePanel {
            panel_id,
            destination,
            target_locus_id,
        } => {
            let dest = match destination.as_str() {
                "LocusMain" => target_locus_id.map(|id| DropDestination::LocusMain(LocusId(id))),
                "LocusSidebar" => {
                    target_locus_id.map(|id| DropDestination::LocusSidebar(LocusId(id)))
                }
                "NewLocus" => Some(DropDestination::NewLocus),
                _ => None,
            };
            if let Some(dest) = dest {
                state.relocate_panel(PanelId(panel_id), dest);
            }
        }
        CoreCommand::ToggleOverview => {
            state.toggle_overview();
        }
        CoreCommand::SetOverviewOpen { open } => {
            state.blur_all_list_filters(None);
            state.overview_open = open;
            if open {
                state.overlay = OverlayMode::None;
            }
        }
        CoreCommand::SwitchLocusIndex { index } => {
            state.overview_open = false;
            state.overlay = OverlayMode::None;
            state.switch_locus_index(index);
        }
        CoreCommand::SwitchLocusById { locus_id } => {
            state.overview_open = false;
            state.overlay = OverlayMode::None;
            state.switch_locus_by_id(LocusId(locus_id));
        }
        CoreCommand::SwitchToRecentLocus => {
            state.overview_open = false;
            state.overlay = OverlayMode::None;
            state.switch_to_recent_locus();
        }
        CoreCommand::StepActiveLocus { forward } => {
            state.overview_open = false;
            state.overlay = OverlayMode::None;
            state.step_active_locus(forward);
        }
        CoreCommand::SetOverlay { mode } => {
            let next = match mode.as_str() {
                "Launcher" => OverlayMode::Launcher,
                "History" => OverlayMode::History,
                "ContextInspector" => OverlayMode::ContextInspector,
                "Help" => OverlayMode::Help,
                _ => OverlayMode::None,
            };
            if next != OverlayMode::None {
                state.overview_open = false;
            }
            if next == OverlayMode::Launcher {
                state.launcher_selected = 0;
            }
            state.overlay = next;
        }
        CoreCommand::SetLauncherQuery { query } => {
            state.launcher_query = query;
            state.launcher_selected = 0;
        }
        CoreCommand::LaunchTemplate {
            kind,
            arg,
            destination,
        } => {
            let key = PanelKey::new(kind, arg);
            match destination.as_str() {
                "Main" => state.launch_into_main(key),
                "NewLocus" => state.launch_into_new_locus(key),
                _ => state.launch_into_sidebar(key, true),
            }
        }
        CoreCommand::SwitchExistingPanel { panel_id } => {
            state.switch_to_existing_panel(PanelId(panel_id));
        }
        CoreCommand::MoveExistingToSidebar { panel_id } => {
            state.launcher_move_existing_to_sidebar(PanelId(panel_id));
        }
        CoreCommand::ExtractExistingToNewLocus { panel_id } => {
            state.overlay = OverlayMode::None;
            state.launcher_query.clear();
            state.extract_panel_to_new_locus(PanelId(panel_id));
        }
        CoreCommand::EditFocusedText { text } => {
            state.edit_focused_text(text);
        }
        CoreCommand::LocalUndo => {
            state.dispatch_local_undo();
        }
        CoreCommand::LocalRedo => {
            state.dispatch_local_redo();
        }
        CoreCommand::CopyFocusedContext => {
            state.copy_focused_context_effect();
        }
        CoreCommand::NavBack => {
            state.nav_back();
        }
        CoreCommand::NavForward => {
            state.nav_forward();
        }
        CoreCommand::NavJumpTo { index } => {
            state.nav_jump_to(index);
        }
        CoreCommand::TriggerGlobalAlert { alert_id } => {
            state.trigger_global_alert(alert_id);
        }
        CoreCommand::DismissGlobalAlert { alert_id } => {
            state.dismiss_global_alert(alert_id);
        }
        CoreCommand::OpenEffects { in_sidebar } => {
            state.open_effects_panel(None, in_sidebar);
        }
        CoreCommand::SimulateSyncError => {
            state.simulate_sync_error();
        }
    }
    let _ = std::mem::size_of::<HierarchyId>();
}

pub fn init_json() -> String {
    let mut rt = runtime().lock().expect("superapp runtime lock poisoned");
    let snap = build_snapshot(&mut rt);
    serde_json::to_string(&snap).expect("failed to serialize AppSnapshot")
}

pub fn dispatch_json(cmd_json: &str) -> String {
    let mut rt = runtime().lock().expect("superapp runtime lock poisoned");
    if let Ok(cmd) = serde_json::from_str::<CoreCommand>(cmd_json) {
        apply_command(&mut rt.state, cmd);
        rt.revision = rt.revision.wrapping_add(1);
    }
    let snap = build_snapshot(&mut rt);
    serde_json::to_string(&snap).expect("failed to serialize AppSnapshot")
}

// =============================================================================
// JNI Exports (`dev.superapp.v2.CoreBridge`)
// =============================================================================

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeInit(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let json = init_json();
    env.new_string(json)
        .expect("failed to allocate JNI string")
        .into_raw()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_superapp_v2_CoreBridge_nativeDispatch(
    mut env: JNIEnv,
    _class: JClass,
    command_json: JString,
) -> jstring {
    let cmd: String = env
        .get_string(&command_json)
        .map(|s| s.into())
        .unwrap_or_default();
    let json = dispatch_json(&cmd);
    env.new_string(json)
        .expect("failed to allocate JNI string")
        .into_raw()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jni_json_roundtrip_and_fold_commands_work() {
        let mut rt = BridgeRuntime {
            state: ShellState::demo(),
            revision: 1,
        };
        let initial = build_snapshot(&mut rt);
        assert_eq!(initial.loci.len(), 3);
        assert_eq!(initial.active_locus, 0);
        assert!(!initial.panels.is_empty());

        // Switch to recent Locus (mobile Ctrl+Tab twin)
        let cmd: CoreCommand = serde_json::from_str(r#"{"type":"switchToRecentLocus"}"#).unwrap();
        apply_command(&mut rt.state, cmd);
        let after = build_snapshot(&mut rt);
        assert_eq!(after.active_locus, 1);

        // Ping-pong right back to Locus 0
        let cmd2: CoreCommand = serde_json::from_str(r#"{"type":"switchToRecentLocus"}"#).unwrap();
        apply_command(&mut rt.state, cmd2);
        let after2 = build_snapshot(&mut rt);
        assert_eq!(after2.active_locus, 0);

        // Open Sidebar and switch sidebar hierarchy
        apply_command(&mut rt.state, CoreCommand::SetSidebarOpen { open: true });
        apply_command(
            &mut rt.state,
            CoreCommand::SelectSidebarHierarchy { index: 1 },
        );
        let sb_snap = build_snapshot(&mut rt);
        assert!(sb_snap.loci[0].sidebar_open);
        assert!(sb_snap.loci[0].sidebar_info.is_some());

        // Filter & mark in Inbox ListView
        let inbox_id = sb_snap.loci[0].main_panel_ids[0];
        apply_command(
            &mut rt.state,
            CoreCommand::SetListFilter {
                panel_id: inbox_id,
                text: "@unread".into(),
            },
        );
        apply_command(
            &mut rt.state,
            CoreCommand::ToggleListMark {
                panel_id: inbox_id,
                row_key: "thr-101".into(),
            },
        );
        let serialized = serde_json::to_string(&build_snapshot(&mut rt)).unwrap();
        assert!(serialized.contains("thr-101"));

        // Clearing filter must clear text AND blur filter_focused so tags UI closes immediately.
        apply_command(
            &mut rt.state,
            CoreCommand::ClearListFilter { panel_id: inbox_id },
        );
        let cleared = build_snapshot(&mut rt);
        let inbox_bricks = &cleared.panels[&inbox_id.to_string()].bricks;
        let lv = inbox_bricks
            .iter()
            .find_map(|b| match b {
                BrickDto::ListView { model } => Some(model),
                _ => None,
            })
            .unwrap();
        assert!(lv.filter_text.is_empty());
        assert!(!lv.filter_focused);
        assert!(lv.autocomplete.is_empty());

        // Focusing filter then moving focus to another panel must also blur filter_focused.
        apply_command(
            &mut rt.state,
            CoreCommand::FocusListFilter {
                panel_id: inbox_id,
                focused: true,
            },
        );
        let thread_id = cleared.loci[0].main_panel_ids[1];
        apply_command(
            &mut rt.state,
            CoreCommand::FocusPanel {
                panel_id: thread_id,
            },
        );
        let moved = build_snapshot(&mut rt);
        let lv2 = moved.panels[&inbox_id.to_string()]
            .bricks
            .iter()
            .find_map(|b| match b {
                BrickDto::ListView { model } => Some(model),
                _ => None,
            })
            .unwrap();
        assert!(!lv2.filter_focused);
    }
}
