//! Renderer for the composable semantic UI bricks of Superapp v2.
//!
//! Current bricks: `Header`, `ListView`, `Meta`, `Text`, `Feed`, `Editor`.
//! True monochrome palette + default multi-line text selection everywhere.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, FontWeight, MouseButton, ScrollHandle, SharedString, UniformListScrollHandle, div,
    prelude::*, px, relative,
};
use superapp_core::{
    Brick, EditorPresentation, FrozenContextPill, NavTarget, PanelId, PanelKey, PanelView,
    TextKind, Tone,
};

use crate::list_widget::{ListWidgetEvent, render_list_view};
use crate::render_agent::{
    render_composer_brick, render_conversation_brick, render_panel_approvals_brick,
};
use crate::render_calendar::{
    SharedCalendarInteraction, render_month_grid, render_time_grid, render_time_tracks,
};
use crate::render_custom::render_custom_node;
use crate::render_files::{DesktopViewerCache, render_file_viewer, render_path_bar};
use crate::render_rich::{
    CopiedCodeBlock, render_attachments_strip, render_form, render_rich_doc,
};
use crate::render_terminal::{SharedTerminalViewState, render_terminal_brick};
use crate::selectable::{SelectableText, SharedSelection};
use crate::shell::SuperappShell;
use crate::text_input::{EditableText, SharedCursor};
use crate::theme::{FONT_MONO, Theme};

/// Optional desktop-only context passed down to `Brick::Terminal` rendering.
#[derive(Clone)]
pub struct TerminalRenderCtx {
    pub session: Option<std::sync::Arc<superapp_terminal::TerminalSession>>,
    pub view_state: SharedTerminalViewState,
    pub shell_entity: gpui::Entity<SuperappShell>,
    pub focus_handle: gpui::FocusHandle,
    pub ime_marked: Option<String>,
    pub find_cursor: SharedCursor,
    pub is_zoomed: bool,
    pub allow_ime: bool,
    pub is_animating: bool,
    pub corner_radius: f32,
    pub card_is_bright: bool,
}

#[derive(Clone, Debug)]
pub enum BlockEvent {
    List(ListWidgetEvent),
    OpenLink {
        panel_id: PanelId,
        target: NavTarget,
    },
    FocusEditor {
        panel_id: PanelId,
    },
    FocusEditorAtCaret {
        panel_id: PanelId,
    },
    FocusFormField {
        panel_id: PanelId,
        field_id: String,
        custom_generation: u64,
    },
    FocusFormFieldAtCaret {
        panel_id: PanelId,
        field_id: String,
        custom_generation: u64,
    },
    SelectFormOption {
        panel_id: PanelId,
        field_id: String,
        value: String,
    },
    ToggleFormField {
        panel_id: PanelId,
        field_id: String,
    },
    AcceptFormSuggestion {
        panel_id: PanelId,
        field_id: String,
        value: String,
    },
    RemoveDraftAttachment {
        panel_id: PanelId,
        attachment_id: String,
    },
    ToggleFeedEntry {
        panel_id: PanelId,
        message_id: String,
    },
    ToggleRichQuote {
        panel_id: PanelId,
        quote_key: String,
    },
    OpenExternalUrl {
        panel_id: PanelId,
        url: String,
    },
    ClickAttachment {
        panel_id: PanelId,
        message_id: String,
        attachment_id: String,
    },
    TriggerPanelAction {
        panel_id: PanelId,
        action_id: String,
    },
    InspectLivePill {
        key: PanelKey,
    },
    InspectFrozenPill {
        pill: FrozenContextPill,
    },
    RemoveComposerPill {
        panel_id: PanelId,
        index: usize,
    },
    ToggleComposerPicker {
        panel_id: PanelId,
    },
    SelectComposerPicker {
        panel_id: PanelId,
        index: usize,
    },
    SelectAgentModel {
        panel_id: PanelId,
        model_id: String,
    },
    SendAgentComposer {
        panel_id: PanelId,
    },
    ToggleAgentThinking {
        panel_id: PanelId,
        turn_id: String,
    },
    ToggleAgentCall {
        panel_id: PanelId,
        call_id: String,
    },
    ResolveAgentApproval {
        chat_id: String,
        run_id: String,
        call_id: String,
        allow: bool,
    },
    CustomPanelCallback {
        panel_id: PanelId,
        generation: u64,
        callback_id: u64,
        payload_json: String,
    },
    TerminalFocusGrid {
        panel_id: PanelId,
    },
    TerminalFocusFind {
        panel_id: PanelId,
    },
    TerminalFindStep {
        panel_id: PanelId,
        older: bool,
    },
    TerminalCloseFind {
        panel_id: PanelId,
    },
    CalendarSelectEvent {
        panel_id: PanelId,
        event_id: String,
    },
    CalendarSelectDate {
        panel_id: PanelId,
        date: String,
    },
    CalendarGridDragCreate {
        panel_id: PanelId,
        date: String,
        start_min: u16,
        end_min: u16,
    },
    CalendarGridDragReschedule {
        panel_id: PanelId,
        event_id: String,
        new_date: String,
        new_start_min: u16,
        new_end_min: u16,
    },
    CalendarTracksSelectSlot {
        panel_id: PanelId,
        start_min: u16,
        duration_mins: u16,
    },
    CalendarFocusFilter {
        panel_id: PanelId,
    },
    CalendarClearFilter {
        panel_id: PanelId,
    },
    MediaTogglePlay {
        panel_id: PanelId,
        media_id: String,
        kind: superapp_core::MediaKind,
        src_url: String,
        muted: bool,
        looping: bool,
        autoplay: bool,
    },
    MediaSeek {
        panel_id: PanelId,
        media_id: String,
        fraction: f32,
    },
    MediaToggleMute {
        panel_id: PanelId,
        media_id: String,
        default_muted: bool,
    },
    FilesNavigateCrumb {
        panel_id: PanelId,
        path: String,
    },
    FilesFocusPathBar {
        panel_id: PanelId,
    },
    FilesAcceptPathCompletion {
        panel_id: PanelId,
        index: usize,
    },
    FilesSubmitPathBar {
        panel_id: PanelId,
    },
    FilesCancelPathBar {
        panel_id: PanelId,
    },
    FilesPdfSelectPage {
        panel_id: PanelId,
        page_index: usize,
    },
    FilesPdfPointerDown {
        panel_id: PanelId,
        doc_id: u64,
        page_index: usize,
        nx: f32,
        ny: f32,
        shift: bool,
        click_count: usize,
    },
    FilesPdfPointerUp {
        panel_id: PanelId,
        doc_id: u64,
        page_index: usize,
        nx: f32,
        ny: f32,
    },
    FilesSeekMedia {
        panel_id: PanelId,
        position_ms: u64,
    },
    FilesMediaScrubStart {
        panel_id: PanelId,
        track_left_x: f32,
        track_width: f32,
        duration_ms: u64,
        position_ms: u64,
    },
    FilesViewerToggleZoom {
        panel_id: PanelId,
        x: f32,
        y: f32,
    },
    FilesImagePanStart {
        panel_id: PanelId,
        start_x: f32,
        start_y: f32,
    },
    PressCodeCopyButton {
        panel_id: PanelId,
    },
    CopyCodeBlock {
        panel_id: PanelId,
        block_id: String,
        text: SharedString,
    },
}

#[allow(clippy::too_many_arguments)]
pub fn render_document<F>(
    panel_id: PanelId,
    view: &Rc<PanelView>,
    panel_width_px: f32,
    is_focused: bool,
    has_preview_child: bool,
    is_editable: bool,
    editing_panel: Option<PanelId>,
    active_form_field: Option<&(PanelId, String)>,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    editor_cursor: &SharedCursor,
    filter_cursor: &SharedCursor,
    form_cursor: &SharedCursor,
    calendar_interaction: &SharedCalendarInteraction,
    path_cursor: &SharedCursor,
    viewer_cache: &DesktopViewerCache,
    list_scrolls: Option<&std::collections::HashMap<String, UniformListScrollHandle>>,
    panel_scroll: Option<&ScrollHandle>,
    caret_scroll: Option<(u64, &Rc<Cell<u64>>)>,
    terminal_ctx: Option<&TerminalRenderCtx>,
    media_snapshots: Option<&std::collections::HashMap<String, crate::media_player::MediaViewSnapshot>>,
    copied_code_block: Option<&CopiedCodeBlock>,
    on_event: F,
) -> Vec<AnyElement>
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    view.document
        .bricks
        .iter()
        .enumerate()
        .map(|(brick_idx, brick)| {
            render_brick(
                panel_id,
                view,
                brick_idx,
                brick,
                panel_width_px,
                is_focused,
                has_preview_child,
                is_editable,
                editing_panel == Some(panel_id),
                active_form_field,
                interactive,
                allow_hover,
                theme,
                selection,
                editor_cursor,
                filter_cursor,
                form_cursor,
                calendar_interaction,
                path_cursor,
                viewer_cache,
                list_scrolls,
                panel_scroll,
                caret_scroll,
                terminal_ctx,
                media_snapshots,
                copied_code_block,
                on_event.clone(),
            )
        })
        .collect()
}

fn text_node(
    id: String,
    text: String,
    interactive: bool,
    selection: &SharedSelection,
    theme: &Theme,
) -> AnyElement {
    if interactive {
        SelectableText::new(id, text, selection.clone(), theme.text_selection_bg).into_any_element()
    } else {
        text.into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn render_brick<F>(
    panel_id: PanelId,
    view: &Rc<PanelView>,
    brick_idx: usize,
    brick: &Brick,
    panel_width_px: f32,
    is_focused: bool,
    has_preview_child: bool,
    is_editable: bool,
    is_editing_active: bool,
    active_form_field: Option<&(PanelId, String)>,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    selection: &SharedSelection,
    editor_cursor: &SharedCursor,
    filter_cursor: &SharedCursor,
    form_cursor: &SharedCursor,
    calendar_interaction: &SharedCalendarInteraction,
    path_cursor: &SharedCursor,
    viewer_cache: &DesktopViewerCache,
    list_scrolls: Option<&std::collections::HashMap<String, UniformListScrollHandle>>,
    panel_scroll: Option<&ScrollHandle>,
    caret_scroll: Option<(u64, &Rc<Cell<u64>>)>,
    terminal_ctx: Option<&TerminalRenderCtx>,
    media_snapshots: Option<&std::collections::HashMap<String, crate::media_player::MediaViewSnapshot>>,
    copied_code_block: Option<&CopiedCodeBlock>,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let bid = format!("p{}-b{}", panel_id.0, brick_idx);

    match brick {
        // 1. Header: Windows Phone display typography + optional inline minimal stats
        // (Category eyebrows are intentionally omitted inside panels; macOS shows root app
        // & focused panel name in the system menu bar.)
        Brick::Header {
            eyebrow: _,
            title,
            stats,
        } => {
            let mut col = div()
                .flex_none()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0));
            col = col.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(28.0))
                    .line_height(relative(1.14))
                    .font_weight(FontWeight::LIGHT)
                    .text_color(theme.ink)
                    .child(text_node(
                        format!("{}-h", bid),
                        title.clone(),
                        interactive,
                        selection,
                        theme,
                    )),
            );
            if !stats.is_empty() {
                col = col.child(
                    div()
                        .mt(px(4.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(14.0))
                        .children(stats.iter().map(|s| {
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .when(matches!(s.tone, Tone::Signal | Tone::Alert), |d| {
                                    d.child(
                                        div()
                                            .w(px(5.5))
                                            .h(px(5.5))
                                            .rounded_full()
                                            .bg(if s.tone == Tone::Alert {
                                                theme.alert
                                            } else {
                                                theme.signal
                                            }),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if s.tone == Tone::Alert {
                                            theme.alert
                                        } else {
                                            theme.ink
                                        })
                                        .child(s.value.clone()),
                                )
                                .when(!s.label.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme.ink_muted)
                                            .child(s.label.clone()),
                                    )
                                })
                        })),
                );
            }
            let header_el = col.into_any_element();
            #[cfg(feature = "test-harness")]
            let header_el = crate::test_probe::probe_layout(
                header_el,
                move |bounds, _clip, _window, cx| {
                    if let Some(probe) = cx.try_global::<crate::test_probe::DesktopTestProbe>() {
                        probe.record_header_bounds(panel_id, bounds);
                    }
                },
            );
            header_el
        }

        // 2. Universal ListView brick
        Brick::ListView(vm) => {
            let on_event = on_event.clone();
            let list_scroll = list_scrolls.and_then(|map| map.get(&vm.id));
            render_list_view(
                panel_id,
                view,
                brick_idx,
                vm,
                is_focused,
                has_preview_child,
                interactive,
                allow_hover,
                theme,
                filter_cursor,
                list_scroll,
                move |lv_ev, window, cx| on_event(BlockEvent::List(lv_ev), window, cx),
            )
        }

        // 3. Meta key-value strip (adaptive key column width so SQL column names never clip)
        Brick::Meta(entries) => {
            let max_key_chars = entries
                .iter()
                .map(|e| e.key.chars().count())
                .max()
                .unwrap_or(0);
            let key_w = ((max_key_chars as f32) * 6.4 + 10.0).clamp(72.0, 152.0);
            div()
                .flex_none()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme.inset_bg)
                .children(entries.iter().enumerate().map(|(i, entry)| {
                    let mut row = div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(12.0))
                        .child(
                            div()
                                .w(px(key_w))
                                .flex_none()
                                .pt(px(2.0))
                                .truncate()
                                .font_family(FONT_MONO)
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.ink_muted)
                                .child(entry.key.clone()),
                        );

                    if let Some(target) = &entry.link {
                        let target = target.clone();
                        let on_event = on_event.clone();
                        row = row.child(
                            div()
                                .id(SharedString::from(format!("{}-ml-{}", bid, i)))
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_size(px(13.0))
                                .line_height(relative(1.4))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.ink)
                                .underline()
                                .when(interactive, |d| {
                                    d.cursor_pointer()
                                        .when(allow_hover, |d| d.hover(|s| s.opacity(0.7)))
                                        .on_click(move |_, window, cx| {
                                            on_event(
                                                BlockEvent::OpenLink {
                                                    panel_id,
                                                    target: target.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                })
                                .child(format!("{} ↗", entry.value)),
                        );
                    } else {
                        row = row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_size(px(13.0))
                                .line_height(relative(1.4))
                                .text_color(theme.ink)
                                .child(text_node(
                                    format!("{}-mv-{}", bid, i),
                                    entry.value.clone(),
                                    interactive,
                                    selection,
                                    theme,
                                )),
                        );
                    }
                    row
                }))
                .into_any_element()
        }

        // 4. Unified Selectable Text brick (Body, Subheading, Quote, Code, Callout)
        Brick::Text(runs) => div()
            .flex_none()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .children(runs.iter().enumerate().map(|(i, run)| {
                let tid = format!("{}-t-{}", bid, i);
                match &run.kind {
                    TextKind::Subheading => div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ink)
                        .child(text_node(
                            tid,
                            run.content.clone(),
                            interactive,
                            selection,
                            theme,
                        ))
                        .into_any_element(),
                    TextKind::Quote => div()
                        .w_full()
                        .min_w_0()
                        .pl(px(12.0))
                        .border_l_2()
                        .border_color(theme.border_preview)
                        .text_size(px(13.5))
                        .line_height(relative(1.55))
                        .text_color(theme.ink_secondary)
                        .child(text_node(
                            tid,
                            run.content.clone(),
                            interactive,
                            selection,
                            theme,
                        ))
                        .into_any_element(),
                    TextKind::Code { language, caption } => div()
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .rounded(px(8.0))
                        .bg(theme.inset_bg)
                        .border_1()
                        .border_color(theme.border_subtle)
                        .overflow_hidden()
                        .child(
                            div()
                                .px(px(11.0))
                                .py(px(5.0))
                                .border_b_1()
                                .border_color(theme.border_subtle)
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .text_size(px(9.5))
                                .font_family(FONT_MONO)
                                .text_color(theme.ink_muted)
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .child(caption.clone().unwrap_or_else(|| language.clone())),
                                )
                                .child(div().flex_none().child(language.clone())),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .p(px(11.0))
                                .font_family(FONT_MONO)
                                .text_size(px(12.0))
                                .line_height(relative(1.5))
                                .text_color(theme.ink)
                                .child(text_node(
                                    tid,
                                    run.content.clone(),
                                    interactive,
                                    selection,
                                    theme,
                                )),
                        )
                        .into_any_element(),
                    TextKind::Callout(tone) => div()
                        .w_full()
                        .min_w_0()
                        .p(px(11.0))
                        .rounded(px(8.0))
                        .bg(theme.tone_soft_bg(*tone))
                        .border_l_2()
                        .border_color(theme.tone_fg(*tone))
                        .text_size(px(13.0))
                        .line_height(relative(1.5))
                        .text_color(theme.ink)
                        .child(text_node(
                            tid,
                            run.content.clone(),
                            interactive,
                            selection,
                            theme,
                        ))
                        .into_any_element(),
                    TextKind::Body => div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(14.0))
                        .line_height(relative(1.6))
                        .text_color(theme.ink_secondary)
                        .child(text_node(
                            tid,
                            run.content.clone(),
                            interactive,
                            selection,
                            theme,
                        ))
                        .into_any_element(),
                }
            }))
            .into_any_element(),

        // 5. Feed (chronological attributed entries: collapsible messages, RichDoc body, attachments, unsent drafts)
        Brick::Feed(entries) => div()
            .flex_none()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .children(entries.iter().enumerate().map(|(i, e)| {
                if e.is_draft {
                    let entry_id = e.id.clone();
                    let on_toggle = on_event.clone();
                    let status_text = e
                        .draft_status
                        .clone()
                        .unwrap_or_else(|| "Unsent draft".into());
                    let mut draft_top = div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("{}-fdh-{}", bid, i)))
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(7.0))
                                .when(interactive && (e.collapsed || entries.len() > 1), |d| {
                                    d.cursor_pointer().on_click(move |_, window, cx| {
                                        on_toggle(
                                            BlockEvent::ToggleFeedEntry {
                                                panel_id,
                                                message_id: entry_id.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(theme.alert)
                                        .text_color(theme.ink_inverse)
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .child("DRAFT"),
                                )
                                .child(
                                    div()
                                        .flex_shrink()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.alert)
                                        .child(status_text),
                                )
                                .when(!e.timestamp.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(10.5))
                                            .text_color(theme.ink_muted)
                                            .child(e.timestamp.clone()),
                                    )
                                }),
                        );

                    let mut draft_actions = div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0));
                    if let Some(target) = e.draft_target.clone() {
                        let on_open = on_event.clone();
                        draft_actions = draft_actions.child(
                            div()
                                .id(SharedString::from(format!("{}-fdd-{}", bid, i)))
                                .flex_none()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .px(px(9.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(theme.ink)
                                .text_color(theme.ink_inverse)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .when(interactive, |d| {
                                    d.cursor_pointer()
                                        .when(allow_hover, |d| d.hover(|s| s.opacity(0.84)))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            on_open(
                                                BlockEvent::OpenLink {
                                                    panel_id,
                                                    target: target.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                })
                                .child("Edit Draft")
                                .child(
                                    div()
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.0))
                                        .text_color(theme.ink_inverse.opacity(0.7))
                                        .child("d"),
                                ),
                        );
                    }
                    let discard_action_id = e
                        .draft_target
                        .as_ref()
                        .and_then(|t| t.arg.strip_prefix("draft:"))
                        .map(|did| format!("thread.discard_draft:{did}"))
                        .unwrap_or_else(|| "thread.discard_draft".into());
                    let on_discard = on_event.clone();
                    draft_actions = draft_actions.child(
                        div()
                            .id(SharedString::from(format!("{}-fdel-{}", bid, i)))
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(theme.panel_focused_bg)
                            .border_1()
                            .border_color(theme.alert.opacity(0.45))
                            .text_color(theme.alert)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(interactive, |d| {
                                d.cursor_pointer()
                                    .when(allow_hover, |d| {
                                        d.hover(|s| s.bg(theme.alert).text_color(theme.ink_inverse))
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        on_discard(
                                            BlockEvent::TriggerPanelAction {
                                                panel_id,
                                                action_id: discard_action_id.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    })
                            })
                            .child("Discard"),
                    );
                    draft_top = draft_top.child(draft_actions);

                    if e.collapsed {
                        let snip = if e.preview_snippet.is_empty() {
                            e.body.lines().next().unwrap_or("Empty draft").to_string()
                        } else {
                            e.preview_snippet.clone()
                        };
                        return div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .px(px(13.0))
                            .py(px(10.0))
                            .rounded(px(9.0))
                            .bg(theme.alert_soft)
                            .border_1()
                            .border_color(theme.alert.opacity(0.38))
                            .child(draft_top)
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.0))
                                    .text_color(theme.ink_secondary)
                                    .child(snip),
                            );
                    }

                    let mut subline_parts = Vec::new();
                    if !e.author.trim().is_empty() {
                        if let Some(ref role) = e.role
                            && !role.trim().is_empty()
                            && role != &e.author
                        {
                            subline_parts.push(format!("from {} <{}>", e.author, role));
                        } else {
                            subline_parts.push(format!("from {}", e.author));
                        }
                    }
                    if let Some(ref recips) = e.recipients_summary
                        && !recips.trim().is_empty()
                    {
                        subline_parts.push(recips.clone());
                    }

                    let mut card = div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(7.0))
                        .p(px(13.0))
                        .rounded(px(9.0))
                        .bg(theme.alert_soft)
                        .border_1()
                        .border_color(theme.alert.opacity(0.38))
                        .child(draft_top);

                    if !subline_parts.is_empty() {
                        card = card.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(theme.ink_secondary)
                                .child(subline_parts.join(" · ")),
                        );
                    }

                    if e.body.trim().is_empty() {
                        card = card.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(12.5))
                                .text_color(theme.ink_muted)
                                .child("Empty draft — click Edit Draft or press d to continue writing"),
                        );
                    } else {
                        card = card.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(13.5))
                                .line_height(relative(1.58))
                                .text_color(theme.ink)
                                .child(text_node(
                                    format!("{}-fd-{}", bid, i),
                                    e.body.clone(),
                                    interactive,
                                    selection,
                                    theme,
                                )),
                        );
                    }

                    if !e.attachments.is_empty() {
                        card = card.child(render_attachments_strip(
                            panel_id,
                            e.id.clone(),
                            format!("{}-fda-{}", bid, i),
                            &e.attachments,
                            interactive,
                            allow_hover,
                            theme,
                            on_event.clone(),
                        ));
                    }

                    return card;
                }

                let entry_id = e.id.clone();
                let on_toggle = on_event.clone();
                let mut header_row = div()
                    .id(SharedString::from(format!("{}-fdh-{}", bid, i)))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .justify_between()
                    .gap(px(8.0))
                    .when(interactive && (e.collapsed || entries.len() > 1), |d| {
                        d.cursor_pointer().on_click(move |_, window, cx| {
                            on_toggle(
                                BlockEvent::ToggleFeedEntry {
                                    panel_id,
                                    message_id: entry_id.clone(),
                                },
                                window,
                                cx,
                            );
                        })
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .gap(px(7.0))
                            .child(
                                div()
                                    .flex_shrink()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.ink)
                                    .child(e.author.clone()),
                            )
                            .when_some(e.role.clone(), |d, role| {
                                d.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.0))
                                        .text_color(theme.ink_muted)
                                        .child(role),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(10.5))
                            .text_color(theme.ink_muted)
                            .child(e.timestamp.clone()),
                    );

                if e.collapsed {
                    let snip = if e.preview_snippet.is_empty() {
                        e.body.lines().next().unwrap_or("").to_string()
                    } else {
                        e.preview_snippet.clone()
                    };
                    header_row = header_row.pb(px(1.0));
                    return div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .px(px(13.0))
                        .py(px(10.0))
                        .rounded(px(9.0))
                        .bg(theme.inset_bg)
                        .border_1()
                        .border_color(theme.border_subtle)
                        .child(header_row)
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(theme.ink_muted)
                                .child(snip),
                        );
                }

                let has_rich = e.rich_body.is_some();
                let mut card = div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .p(px(13.0))
                    .rounded(px(9.0))
                    .bg(if has_rich {
                        theme.panel_focused_bg
                    } else if e.emphasized {
                        theme.cursor_bg
                    } else {
                        theme.inset_bg
                    })
                    .when(has_rich, |d| d.border_1().border_color(theme.border_subtle))
                    .child(header_row);

                if let Some(ref recips) = e.recipients_summary {
                    card = card.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(theme.ink_muted)
                            .child(recips.clone()),
                    );
                }

                if let Some(ref rich) = e.rich_body {
                    card = card.child(render_rich_doc(
                        panel_id,
                        format!("{}-fdr-{}", bid, i),
                        rich,
                        (panel_width_px - 74.0).max(200.0),
                        interactive,
                        allow_hover,
                        theme,
                        selection,
                        media_snapshots,
                        copied_code_block,
                        on_event.clone(),
                    ));
                } else {
                    card = card.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(px(13.5))
                            .line_height(relative(1.58))
                            .text_color(theme.ink)
                            .child(text_node(
                                format!("{}-fd-{}", bid, i),
                                e.body.clone(),
                                interactive,
                                selection,
                                theme,
                            )),
                    );
                }

                if !e.attachments.is_empty() {
                    card = card.child(render_attachments_strip(
                        panel_id,
                        e.id.clone(),
                        format!("{}-fda-{}", bid, i),
                        &e.attachments,
                        interactive,
                        allow_hover,
                        theme,
                        on_event.clone(),
                    ));
                }

                card
            }))
            .into_any_element(),

        // 7. Native RichDocument brick (Reader / Original View, zero WebView)
        Brick::RichDocument(rich_doc) => render_rich_doc(
            panel_id,
            format!("{}-rd", bid),
            rich_doc,
            (panel_width_px - 48.0).max(200.0),
            interactive,
            allow_hover,
            theme,
            selection,
            media_snapshots,
            copied_code_block,
            on_event,
        ),

        // 8. Structured Form brick (From alias picker, To/Cc/Subject/Token inputs, Attachments)
        Brick::Form(fields) => render_form(
            panel_id,
            format!("{}-fm", bid),
            fields,
            active_form_field,
            interactive,
            allow_hover,
            theme,
            form_cursor,
            on_event,
        ),

        // 6. Editor (live editable surface with native macOS shortcuts, CommonMark source spans, & local Cmd+Z)
        Brick::Editor {
            label,
            content,
            placeholder,
            status,
            presentation,
            syntax: _,
            style_spans,
            read_only,
            error,
            ..
        } => {
            let can_edit = interactive && is_editable && !*read_only;
            let show_editing = can_edit && is_editing_active;
            let on_body_down = on_event.clone();
            let on_caret_focus = on_event.clone();

            let build_editor_child = || -> AnyElement {
                if can_edit {
                    let mut ed = EditableText::new(
                        format!("{}-ed-txt", bid),
                        content.clone(),
                        Some(SharedString::from(placeholder.clone())),
                        editor_cursor.clone(),
                        show_editing,
                        theme.text_selection_bg,
                        theme.ink,
                        theme.ink_muted,
                    )
                    .style_spans(style_spans.clone(), theme.ink_secondary)
                    .on_focus(move |window, cx| {
                        on_caret_focus(
                            BlockEvent::FocusEditorAtCaret { panel_id },
                            window,
                            cx,
                        );
                    });
                    if show_editing
                        && let (Some(scroll), Some((desired, applied))) =
                            (panel_scroll, caret_scroll)
                    {
                        ed = ed.caret_autoscroll(scroll.clone(), desired, applied.clone());
                    }
                    ed.into_any_element()
                } else {
                    let readonly_text = if content.is_empty() {
                        placeholder.clone()
                    } else {
                        content.clone()
                    };
                    text_node(
                        format!("{}-ed-txt", bid),
                        readonly_text,
                        interactive,
                        selection,
                        theme,
                    )
                }
            };

            let error_banner = error.as_ref().map(|err| {
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(11.0))
                    .py(px(8.0))
                    .rounded(px(7.0))
                    .bg(theme.tone_soft_bg(Tone::Alert))
                    .border_1()
                    .border_color(theme.alert)
                    .text_size(px(12.0))
                    .line_height(relative(1.45))
                    .text_color(theme.alert)
                    .child(err.clone())
            });

            if matches!(presentation, EditorPresentation::Document) {
                let mut root = div()
                    .id(SharedString::from(format!("{}-ed", bid)))
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(10.0));
                if let Some(banner) = error_banner {
                    root = root.child(banner);
                }
                if !status.is_empty() {
                    root = root.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .text_size(px(10.5))
                            .font_family(FONT_MONO)
                            .text_color(theme.ink_muted)
                            .child(status.clone()),
                    );
                }
                root = root.child(
                    div()
                        .id(SharedString::from(format!("{}-ed-body", bid)))
                        .w_full()
                        .min_w_0()
                        .min_h(px(280.0))
                        .pb(px(12.0))
                        .font_family(FONT_MONO)
                        .text_size(px(13.5))
                        .line_height(relative(1.65))
                        .text_color(if !can_edit && content.is_empty() {
                            theme.ink_muted
                        } else if !is_editable || *read_only {
                            theme.ink_secondary
                        } else {
                            theme.ink
                        })
                        .when(can_edit, |d| {
                            d.cursor_text().on_mouse_down(
                                MouseButton::Left,
                                move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_body_down(BlockEvent::FocusEditor { panel_id }, window, cx);
                                },
                            )
                        })
                        .child(build_editor_child()),
                );
                return root.into_any_element();
            }

            let mut card = div()
                .id(SharedString::from(format!("{}-ed", bid)))
                .flex_none()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .rounded(px(9.0))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(if show_editing {
                    theme.border_focused
                } else {
                    theme.border_subtle
                })
                .child(
                    div()
                        .px(px(13.0))
                        .py(px(7.0))
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if show_editing {
                                    theme.ink
                                } else {
                                    theme.ink_muted
                                })
                                .child(if show_editing {
                                    format!("{} · TYPING", label)
                                } else {
                                    label.clone()
                                }),
                        )
                        .when(!status.is_empty(), |hdr| {
                            hdr.child(
                                div()
                                    .flex_none()
                                    .text_size(px(10.5))
                                    .font_family(FONT_MONO)
                                    .text_color(theme.ink_muted)
                                    .child(status.clone()),
                            )
                        }),
                );
            if let Some(banner) = error_banner {
                card = card.child(div().px(px(12.0)).pt(px(10.0)).child(banner));
            }
            card.child(
                div()
                    .id(SharedString::from(format!("{}-ed-body", bid)))
                    .w_full()
                    .min_w_0()
                    .p(px(14.0))
                    .min_h(px(220.0))
                    .text_size(px(14.0))
                    .line_height(relative(1.62))
                    .text_color(if !can_edit && content.is_empty() {
                        theme.ink_muted
                    } else if !is_editable || *read_only {
                        theme.ink_secondary
                    } else {
                        theme.ink
                    })
                    .when(can_edit, |d| {
                        d.cursor_text().on_mouse_down(
                            MouseButton::Left,
                            move |_, window, cx| {
                                cx.stop_propagation();
                                on_body_down(BlockEvent::FocusEditor { panel_id }, window, cx);
                            },
                        )
                    })
                    .child(build_editor_child()),
            )
            .into_any_element()
        }
        Brick::Conversation(conv) => render_conversation_brick(
            panel_id,
            &bid,
            conv,
            panel_width_px,
            interactive,
            allow_hover,
            theme,
            selection,
            copied_code_block,
            on_event,
        ),
        Brick::Composer(comp) => render_composer_brick(
            panel_id,
            &bid,
            comp,
            is_focused,
            is_editing_active,
            interactive,
            theme,
            editor_cursor,
            on_event,
        ),
        Brick::Custom(node) => render_custom_node(
            panel_id,
            view.custom_panel_generation,
            &bid,
            node,
            active_form_field,
            interactive,
            allow_hover,
            theme,
            selection,
            form_cursor,
            on_event,
        ),
        Brick::Terminal(term) => {
            if let Some(tctx) = terminal_ctx {
                render_terminal_brick(
                    panel_id,
                    term,
                    tctx.session.clone(),
                    tctx.view_state.clone(),
                    tctx.shell_entity.clone(),
                    tctx.focus_handle.clone(),
                    tctx.ime_marked.clone(),
                    &tctx.find_cursor,
                    is_focused,
                    interactive,
                    tctx.is_zoomed,
                    tctx.allow_ime,
                    tctx.is_animating,
                    tctx.corner_radius,
                    tctx.card_is_bright,
                    theme,
                    on_event,
                )
            } else {
                div().into_any_element()
            }
        }
        Brick::TimeGrid(model) => render_time_grid(
            panel_id,
            &bid,
            model,
            is_focused,
            interactive,
            allow_hover,
            theme,
            filter_cursor,
            calendar_interaction,
            on_event,
        ),
        Brick::MonthGrid(model) => render_month_grid(
            panel_id,
            &bid,
            model,
            is_focused,
            interactive,
            allow_hover,
            theme,
            filter_cursor,
            on_event,
        ),
        Brick::TimeTracks(model) => render_time_tracks(
            panel_id,
            &bid,
            model,
            interactive,
            allow_hover,
            theme,
            calendar_interaction,
            on_event,
        ),
        Brick::PathBar(model) => render_path_bar(
            panel_id,
            model,
            interactive,
            is_focused,
            theme,
            path_cursor,
            Rc::new(on_event),
        ),
        Brick::FileViewer(model) => render_file_viewer(
            panel_id,
            model,
            panel_width_px,
            interactive,
            theme,
            selection,
            viewer_cache,
            Rc::new(on_event),
        ),
        Brick::PanelApprovals(cards) => render_panel_approvals_brick(
            panel_id,
            &bid,
            cards,
            interactive,
            theme,
            selection,
            on_event,
        ),
    }
}
