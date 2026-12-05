//! Native GPUI Metal spatial Calendar bricks (`TimeGrid`, `MonthGrid`, `TimeTracks`).
//!
//! - Strictly monochrome light palette (`#F2F2F2` canvas, `#FFFFFF` surface, `#111111` ink;
//!   Vermilion `#D9381E` reserved strictly for the live now-line & stale/error warnings;
//!   Signal Blue `#1A56DB` reserved strictly for the tiny needs-reply dot).
//! - 15-minute snapped drag-to-create, drag-to-move, and bottom-edge resize on `TimeGrid`.
//! - Zero-waste pointer tracking: `CalendarInteractionState::update_drag_pointer` returns `true`
//!   ONLY when the snapped 15-minute slot or column actually changes, so 10,000 sub-pixel moves
//!   never spam frame redraws.
//! - Pure GPUI elements so `ScaledSubtree` 4-tap RGSS Overview zoom runs effortlessly at 120 FPS.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, FontWeight, MouseButton, Pixels, SharedString, canvas, div, prelude::*, px,
    relative,
};
use superapp_core::{
    MonthGridModel, PanelId, TimeGridModel, TimeTracksModel, TrackBusyBlock, TrackCoverage,
    format_hm, sanitize_single_line,
};

use crate::render_ui::BlockEvent;
use crate::text_input::{EditableText, SharedCursor};
use crate::theme::{FONT_MONO, Theme};

/// Vertical pixel height per hour in `TimeGrid` (`48px / hr` -> `12px` per 15-min snap step).
pub const GRID_HOUR_HEIGHT_PX: f32 = 48.0;
pub const GRID_TOTAL_HEIGHT_PX: f32 = GRID_HOUR_HEIGHT_PX * 24.0;
pub const GRID_GUTTER_WIDTH_PX: f32 = 46.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActiveGridDragKind {
    Create {
        anchor_min: u16,
    },
    Move {
        event_id: String,
        duration_mins: u16,
        grab_offset_min: u16,
    },
    ResizeEnd {
        event_id: String,
        fixed_start_min: u16,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveGridDrag {
    pub panel_id: PanelId,
    pub kind: ActiveGridDragKind,
    pub col: u8,
    pub date: String,
    pub start_min: u16,
    pub end_min: u16,
    pub orig_col: u8,
    pub orig_date: String,
    pub orig_start_min: u16,
    pub orig_end_min: u16,
    pub origin_y_px: Option<f32>,
    pub has_moved: bool,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompletedGridDrag {
    Create {
        panel_id: PanelId,
        date: String,
        start_min: u16,
        end_min: u16,
    },
    Reschedule {
        panel_id: PanelId,
        event_id: String,
        new_date: String,
        new_start_min: u16,
        new_end_min: u16,
    },
}

/// Shared pointer-drag, bounds, and hover state for Calendar bricks (lives on `SuperappShell`).
#[derive(Default)]
pub struct CalendarInteractionState {
    pub active_drag: Option<ActiveGridDrag>,
    pub hovered_busy: Option<(PanelId, String, TrackBusyBlock)>,
    pub grid_col_bounds: HashMap<(PanelId, u8), Bounds<Pixels>>,
    pub track_bar_bounds: HashMap<PanelId, Bounds<Pixels>>,
    pub track_scrubbing: Option<PanelId>,
    pub last_track_scrub_min: Option<u16>,
    pub total_drag_moves: usize,
    pub snap_transition_redraws: usize,
}

pub type SharedCalendarInteraction = Rc<RefCell<CalendarInteractionState>>;

const DRAG_ACTIVATION_THRESHOLD_PX: f32 = 6.0;

impl CalendarInteractionState {
    pub fn record_col_bounds(&mut self, panel_id: PanelId, col: u8, bounds: Bounds<Pixels>) {
        self.grid_col_bounds.insert((panel_id, col), bounds);
    }

    pub fn local_y_for_col(&self, panel_id: PanelId, col: u8, window_y: Pixels) -> f32 {
        let raw_y: f32 = window_y.into();
        if let Some(b) = self.grid_col_bounds.get(&(panel_id, col)) {
            let origin_y: f32 = b.origin.y.into();
            let height: f32 = b.size.height.into();
            if height > 1.0 {
                return ((raw_y - origin_y) / height).clamp(0.0, 1.0) * GRID_TOTAL_HEIGHT_PX;
            }
            return (raw_y - origin_y).clamp(0.0, GRID_TOTAL_HEIGHT_PX);
        }
        raw_y.clamp(0.0, GRID_TOTAL_HEIGHT_PX)
    }

    pub fn record_track_bar_bounds(&mut self, panel_id: PanelId, bounds: Bounds<Pixels>) {
        self.track_bar_bounds.insert(panel_id, bounds);
    }

    pub fn snapped_min_for_track_x(
        &self,
        panel_id: PanelId,
        window_x: Pixels,
        win_start: u16,
        win_end: u16,
        duration_mins: u16,
    ) -> Option<u16> {
        let b = self.track_bar_bounds.get(&panel_id)?;
        let width: f32 = b.size.width.into();
        if width <= 1.0 {
            return None;
        }
        let origin_x: f32 = b.origin.x.into();
        let raw_x: f32 = window_x.into();
        let frac = ((raw_x - origin_x) / width).clamp(0.0, 1.0);
        let span = win_end.saturating_sub(win_start).max(15) as f32;
        let raw_min = win_start + (frac * span).floor() as u16;
        let max_start = win_end.saturating_sub(duration_mins).max(win_start);
        let snapped = ((raw_min / 15) * 15).clamp(win_start, max_start);
        Some((snapped / 15) * 15)
    }

    pub fn snap_y_to_15min(y_px: f32) -> u16 {
        let clamped = y_px.clamp(0.0, GRID_TOTAL_HEIGHT_PX);
        let raw_mins = (clamped / GRID_HOUR_HEIGHT_PX) * 60.0;
        ((raw_mins / 15.0).round() as i32 * 15).clamp(0, 24 * 60) as u16
    }

    /// Floors `y_px` to the start of the clicked 15-minute slot so clicking at 14:08 starts at 14:00.
    pub fn snap_y_floor_15min(y_px: f32) -> u16 {
        let clamped = y_px.clamp(0.0, GRID_TOTAL_HEIGHT_PX);
        let raw_mins = (clamped / GRID_HOUR_HEIGHT_PX) * 60.0;
        ((raw_mins / 15.0).floor() as i32 * 15).clamp(0, 23 * 60 + 45) as u16
    }

    pub fn cancel_drag(&mut self) -> bool {
        self.active_drag.take().is_some()
    }

    pub fn set_active_drag_label(&mut self, label: String) {
        if let Some(ref mut d) = self.active_drag {
            d.label = label;
        }
    }

    pub fn begin_create(&mut self, panel_id: PanelId, col: u8, date: String, start_min: u16) {
        let s = (start_min / 15) * 15;
        let s = s.min(23 * 60 + 30);
        let origin_y = (s as f32 / 60.0) * GRID_HOUR_HEIGHT_PX;
        self.begin_create_at(panel_id, col, date, start_min, Some(origin_y));
    }

    pub fn begin_create_at(
        &mut self,
        panel_id: PanelId,
        col: u8,
        date: String,
        start_min: u16,
        origin_y_px: Option<f32>,
    ) {
        let s = (start_min / 15) * 15;
        let s = s.min(23 * 60 + 30);
        let e = (s + 30).min(24 * 60);
        self.active_drag = Some(ActiveGridDrag {
            panel_id,
            kind: ActiveGridDragKind::Create { anchor_min: s },
            col,
            date: date.clone(),
            start_min: s,
            end_min: e,
            orig_col: col,
            orig_date: date,
            orig_start_min: s,
            orig_end_min: e,
            origin_y_px,
            has_moved: false,
            label: "New Event".into(),
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn begin_move(
        &mut self,
        panel_id: PanelId,
        event_id: String,
        col: u8,
        date: String,
        start_min: u16,
        end_min: u16,
        grab_min: u16,
        origin_y_px: Option<f32>,
    ) {
        let duration = end_min.saturating_sub(start_min).max(15);
        let grab_offset = grab_min.saturating_sub(start_min).min(duration);
        let e = (start_min + duration).min(24 * 60);
        self.active_drag = Some(ActiveGridDrag {
            panel_id,
            kind: ActiveGridDragKind::Move {
                event_id,
                duration_mins: duration,
                grab_offset_min: grab_offset,
            },
            col,
            date: date.clone(),
            start_min,
            end_min: e,
            orig_col: col,
            orig_date: date,
            orig_start_min: start_min,
            orig_end_min: e,
            origin_y_px,
            has_moved: false,
            label: String::new(),
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn begin_resize(
        &mut self,
        panel_id: PanelId,
        event_id: String,
        col: u8,
        date: String,
        start_min: u16,
        end_min: u16,
        origin_y_px: Option<f32>,
    ) {
        let e = end_min.max(start_min.saturating_add(15)).min(24 * 60);
        self.active_drag = Some(ActiveGridDrag {
            panel_id,
            kind: ActiveGridDragKind::ResizeEnd {
                event_id,
                fixed_start_min: start_min,
            },
            col,
            date: date.clone(),
            start_min,
            end_min: e,
            orig_col: col,
            orig_date: date,
            orig_start_min: start_min,
            orig_end_min: e,
            origin_y_px,
            has_moved: false,
            label: String::new(),
        });
    }

    /// Updates an active drag from a raw pixel pointer move inside a day column.
    ///
    /// Returns `true` **ONLY** when the snapped 15-minute slot or column actually changed
    /// (guaranteeing zero unnecessary GPUI frame redraws on sub-pixel pointer jitter).
    pub fn update_drag_pointer(&mut self, col: u8, date: &str, y_px: f32) -> bool {
        self.total_drag_moves += 1;
        let Some(ref mut drag) = self.active_drag else {
            return false;
        };
        if !drag.has_moved {
            let moved_px = drag
                .origin_y_px
                .is_none_or(|oy| (y_px - oy).abs() >= DRAG_ACTIVATION_THRESHOLD_PX);
            if moved_px || col != drag.orig_col || date != drag.orig_date {
                drag.has_moved = true;
            } else {
                return false;
            }
        }
        let snapped = Self::snap_y_to_15min(y_px);
        let (new_col, new_date, new_start, new_end) = match &drag.kind {
            ActiveGridDragKind::Create { anchor_min } => {
                let a = *anchor_min;
                let (s, e) = if snapped >= a {
                    (a, snapped.max(a.saturating_add(15)).min(24 * 60))
                } else {
                    (snapped, a.max(snapped.saturating_add(15)).min(24 * 60))
                };
                (drag.col, drag.date.clone(), s, e)
            }
            ActiveGridDragKind::Move {
                duration_mins,
                grab_offset_min,
                ..
            } => {
                let raw_start = snapped.saturating_sub(*grab_offset_min);
                let s = ((raw_start / 15) * 15).min((24u16 * 60).saturating_sub(*duration_mins));
                let e = (s + *duration_mins).min(24 * 60);
                (col, date.to_string(), s, e)
            }
            ActiveGridDragKind::ResizeEnd {
                fixed_start_min, ..
            } => {
                let s = *fixed_start_min;
                let e = snapped.max(s.saturating_add(15)).min(24 * 60);
                (drag.col, drag.date.clone(), s, e)
            }
        };

        if drag.col == new_col
            && drag.start_min == new_start
            && drag.end_min == new_end
            && drag.date == new_date
        {
            return false;
        }
        drag.col = new_col;
        drag.date = new_date;
        drag.start_min = new_start;
        drag.end_min = new_end;
        self.snap_transition_redraws += 1;
        true
    }

    pub fn finish_drag(&mut self) -> Option<CompletedGridDrag> {
        let drag = self.active_drag.take()?;
        match drag.kind {
            ActiveGridDragKind::Create { .. } => Some(CompletedGridDrag::Create {
                panel_id: drag.panel_id,
                date: drag.date,
                start_min: drag.start_min,
                end_min: drag.end_min,
            }),
            ActiveGridDragKind::Move { event_id, .. }
            | ActiveGridDragKind::ResizeEnd { event_id, .. } => {
                // Plain click without meaningful drag motion / slot change NEVER triggers a reschedule!
                if !drag.has_moved
                    || (drag.date == drag.orig_date
                        && drag.start_min == drag.orig_start_min
                        && drag.end_min == drag.orig_end_min)
                {
                    return None;
                }
                Some(CompletedGridDrag::Reschedule {
                    panel_id: drag.panel_id,
                    event_id,
                    new_date: drag.date,
                    new_start_min: drag.start_min,
                    new_end_min: drag.end_min,
                })
            }
        }
    }

    pub fn set_hovered_busy(
        &mut self,
        next: Option<(PanelId, String, TrackBusyBlock)>,
    ) -> bool {
        if self.hovered_busy == next {
            return false;
        }
        self.hovered_busy = next;
        true
    }
}

// =============================================================================
// 1. TimeGrid Brick Renderer (1–7 Day / Week Schedule)
// =============================================================================

#[allow(clippy::too_many_arguments)]
pub fn render_time_grid<F>(
    panel_id: PanelId,
    bid: &str,
    model: &TimeGridModel,
    is_panel_focused: bool,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    filter_cursor: &SharedCursor,
    interaction: &SharedCalendarInteraction,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let show_filter = model.filter_focused || !model.filter_text.is_empty();
    let day_count = model.days.len().max(1);
    let active_drag = interaction
        .borrow()
        .active_drag
        .clone()
        .filter(|d| d.panel_id == panel_id);

    let mut root = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.0));

    // Optional inline `/` filter bar (shown when active or non-empty) + subtle status strip.
    if show_filter {
        let is_active = model.filter_focused && is_panel_focused && interactive;
        let on_focus = on_event.clone();
        let on_clear = on_event.clone();
        root = root.child(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .id(SharedString::from(format!("{bid}-cal-filter")))
                        .h(px(30.0))
                        .px(px(10.0))
                        .rounded(px(7.0))
                        .bg(theme.inset_bg)
                        .border_1()
                        .border_color(if !model.filter_errors.is_empty() {
                            theme.alert
                        } else if is_active {
                            theme.border_focused
                        } else {
                            theme.border_subtle
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .when(interactive, |d| {
                            d.cursor_text().on_mouse_down(
                                MouseButton::Left,
                                move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_focus(
                                        BlockEvent::CalendarFocusFilter { panel_id },
                                        window,
                                        cx,
                                    );
                                },
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5))
                                .text_color(theme.ink)
                                .child(if interactive {
                                    EditableText::new(
                                        format!("{bid}-cal-flt-ed"),
                                        model.filter_text.clone(),
                                        Some(SharedString::from("Filter @calendar: @with: @video…")),
                                        filter_cursor.clone(),
                                        is_active,
                                        theme.text_selection_bg,
                                        theme.ink,
                                        theme.ink_muted,
                                    )
                                    .into_any_element()
                                } else {
                                    model.filter_text.clone().into_any_element()
                                }),
                        )
                        .when(!model.filter_text.is_empty() && interactive, |d| {
                            d.child(
                                div()
                                    .id(SharedString::from(format!("{bid}-cal-flt-clr")))
                                    .text_size(px(11.0))
                                    .text_color(theme.ink_muted)
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| {
                                        on_clear(
                                            BlockEvent::CalendarClearFilter { panel_id },
                                            window,
                                            cx,
                                        );
                                    })
                                    .child("×"),
                            )
                        }),
                )
                .when(!model.filter_errors.is_empty(), |d| {
                    d.child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(theme.alert_soft)
                            .text_size(px(11.0))
                            .text_color(theme.alert)
                            .child(model.filter_errors.join(" · ")),
                    )
                }),
        );
    }

    // Compact status line (date range, display zone, sync freshness).
    if !model.status_line.is_empty() {
        root = root.child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(2.0))
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(10.5))
                        .text_color(theme.ink_muted)
                        .child(sanitize_single_line(&model.status_line)),
                )
                .when(model.loading, |d| {
                    d.child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(10.0))
                            .text_color(theme.ink_secondary)
                            .child("Loading…"),
                    )
                }),
        );
    }

    // Day column headers (Mon 15, Tue 16, ...)
    root = root.child(
        div()
            .flex_none()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .pb(px(5.0))
            .child(
                div()
                    .w(px(GRID_GUTTER_WIDTH_PX))
                    .flex_none()
                    .font_family(FONT_MONO)
                    .text_size(px(9.5))
                    .text_color(theme.ink_muted)
                    .child(short_tz_label(&model.display_zone)),
            )
            .children(model.days.iter().enumerate().map(|(di, day)| {
                let date_c = day.date.clone();
                let on_day = on_event.clone();
                div()
                    .id(SharedString::from(format!("{bid}-dh-{di}")))
                    .flex_1()
                    .min_w_0()
                    .px(px(4.0))
                    .py(px(2.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(px(5.0))
                    .when(interactive, |d| {
                        d.cursor_pointer().on_click(move |_, window, cx| {
                            on_day(
                                BlockEvent::CalendarSelectDate {
                                    panel_id,
                                    date: date_c.clone(),
                                },
                                window,
                                cx,
                            );
                        })
                    })
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if day.is_today || day.is_selected {
                                theme.ink
                            } else {
                                theme.ink_muted
                            })
                            .child(day.weekday_short.clone()),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(99.0))
                            .bg(if day.is_today {
                                theme.ink
                            } else if day.is_selected {
                                theme.cursor_bg
                            } else {
                                gpui::transparent_black()
                            })
                            .font_family(FONT_MONO)
                            .text_size(px(11.0))
                            .font_weight(if day.is_today {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if day.is_today {
                                theme.panel_focused_bg
                            } else {
                                theme.ink
                            })
                            .child(day.day_num.clone()),
                    )
            })),
    );

    // Optional All-Day Strip
    if !model.all_day_items.is_empty() {
        let max_slot = model
            .all_day_items
            .iter()
            .map(|i| i.row_slot)
            .max()
            .unwrap_or(0) as usize
            + 1;
        let strip_h = (max_slot as f32) * 22.0 + 4.0;
        let on_toggle = on_event.clone();
        root = root.child(
            div()
                .flex_none()
                .w_full()
                .flex()
                .flex_row()
                .items_start()
                .border_b_1()
                .border_color(theme.border_subtle)
                .pb(px(4.0))
                .child(
                    div()
                        .w(px(GRID_GUTTER_WIDTH_PX))
                        .flex_none()
                        .pt(px(3.0))
                        .font_family(FONT_MONO)
                        .text_size(px(9.0))
                        .text_color(theme.ink_muted)
                        .child("ALL"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .relative()
                                .w_full()
                                .h(px(strip_h))
                                .children(model.all_day_items.iter().enumerate().map(|(idx, item)| {
                                    let left_pct = (item.start_col as f32) / (day_count as f32);
                                    let width_pct = (item.span_cols.max(1) as f32) / (day_count as f32);
                                    let top_px = (item.row_slot as f32) * 22.0;
                                    let ev_id = item.event_id.clone();
                                    let on_ev = on_event.clone();
                                    div()
                                        .id(SharedString::from(format!("{bid}-ad-{idx}")))
                                        .absolute()
                                        .top(px(top_px))
                                        .left(relative(left_pct))
                                        .w(relative(width_pct))
                                        .px(px(2.0))
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("{bid}-adp-{idx}")))
                                                .w_full()
                                                .h(px(19.0))
                                                .px(px(6.0))
                                                .rounded(px(4.0))
                                                .bg(if item.is_selected {
                                                    theme.ink
                                                } else {
                                                    theme.inset_bg
                                                })
                                                .border_1()
                                                .border_color(if item.is_selected {
                                                    theme.ink
                                                } else {
                                                    theme.border
                                                })
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(4.0))
                                                .overflow_hidden()
                                                .when(interactive, |d| {
                                                    d.cursor_pointer().on_click(
                                                        move |_, window, cx| {
                                                            on_ev(
                                                                BlockEvent::CalendarSelectEvent {
                                                                    panel_id,
                                                                    event_id: ev_id.clone(),
                                                                },
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )
                                                })
                                                .when(item.needs_reply, |d| {
                                                    d.child(
                                                        div()
                                                            .w(px(5.0))
                                                            .h(px(5.0))
                                                            .flex_none()
                                                            .rounded(px(99.0))
                                                            .bg(theme.signal),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(if item.is_selected {
                                                            theme.panel_focused_bg
                                                        } else if item.declined {
                                                            theme.ink_muted
                                                        } else {
                                                            theme.ink
                                                        })
                                                        .child(sanitize_single_line(&item.title)),
                                                ),
                                        )
                                })),
                        )
                        .when(model.all_day_overflow > 0 || model.all_day_expanded, |d| {
                            let label = if model.all_day_expanded {
                                "Show less".to_string()
                            } else {
                                format!("+{} more", model.all_day_overflow)
                            };
                            d.child(
                                div()
                                    .id(SharedString::from(format!("{bid}-ad-more")))
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.0))
                                    .text_color(theme.ink_secondary)
                                    .when(interactive, |el| {
                                        el.cursor_pointer().on_click(move |_, window, cx| {
                                            on_toggle(
                                                BlockEvent::TriggerPanelAction {
                                                    panel_id,
                                                    action_id: "calendar.toggle_all_day".into(),
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                    })
                                    .child(label),
                            )
                        }),
                ),
        );
    }

    // 24-Hour Spatial Grid Canvas
    let mut hour_gutter = div()
        .w(px(GRID_GUTTER_WIDTH_PX))
        .h(px(GRID_TOTAL_HEIGHT_PX))
        .flex_none()
        .relative();
    for h in 0..24u16 {
        hour_gutter = hour_gutter.child(
            div()
                .absolute()
                .top(px((h as f32) * GRID_HOUR_HEIGHT_PX - 6.0))
                .left(px(0.0))
                .w(px(GRID_GUTTER_WIDTH_PX - 6.0))
                .text_right()
                .font_family(FONT_MONO)
                .text_size(px(9.5))
                .text_color(theme.ink_muted)
                .child(if h == 0 {
                    String::new()
                } else {
                    format!("{h:02}:00")
                }),
        );
    }

    let finish_drag_cb = {
        let inter_up = interaction.clone();
        let on_up = on_event.clone();
        move |window: &mut gpui::Window, cx: &mut gpui::App| {
            let has_panel_drag = inter_up
                .borrow()
                .active_drag
                .as_ref()
                .is_some_and(|d| d.panel_id == panel_id);
            if !has_panel_drag {
                return;
            }
            let finished = inter_up.borrow_mut().finish_drag();
            if let Some(done) = finished {
                match done {
                    CompletedGridDrag::Create {
                        panel_id,
                        date,
                        start_min,
                        end_min,
                    } => {
                        on_up(
                            BlockEvent::CalendarGridDragCreate {
                                panel_id,
                                date,
                                start_min,
                                end_min,
                            },
                            window,
                            cx,
                        );
                    }
                    CompletedGridDrag::Reschedule {
                        panel_id,
                        event_id,
                        new_date,
                        new_start_min,
                        new_end_min,
                    } => {
                        on_up(
                            BlockEvent::CalendarGridDragReschedule {
                                panel_id,
                                event_id,
                                new_date,
                                new_start_min,
                                new_end_min,
                            },
                            window,
                            cx,
                        );
                    }
                }
            } else {
                window.refresh();
            }
        }
    };

    let finish_in = finish_drag_cb.clone();
    let finish_out = finish_drag_cb;
    let columns_el = div()
        .id(SharedString::from(format!("{bid}-grid-cols")))
        .flex_1()
        .min_w_0()
        .h(px(GRID_TOTAL_HEIGHT_PX))
        .flex()
        .flex_row()
        .when(interactive, |d| {
            d.on_mouse_up(MouseButton::Left, move |_, window, cx| {
                finish_in(window, cx);
            })
            .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
                finish_out(window, cx);
            })
        })
        .children(model.days.iter().enumerate().map(|(col_idx, day)| {
            let col_u8 = col_idx as u8;
            let day_date = day.date.clone();
            let col_blocks: Vec<_> = model
                .blocks
                .iter()
                .filter(|b| b.col == col_u8)
                .collect();

            let mut col_div = div()
                .id(SharedString::from(format!("{bid}-col-{col_idx}")))
                .flex_1()
                .min_w_0()
                .h(px(GRID_TOTAL_HEIGHT_PX))
                .relative()
                .border_l_1()
                .border_color(theme.border_subtle)
                .bg(if day.is_weekend {
                    theme.inset_bg.opacity(0.45)
                } else {
                    gpui::transparent_black()
                });

            // Hour & half-hour horizontal rules (pure lightweight painted lines).
            for h in 0..24u16 {
                let y = (h as f32) * GRID_HOUR_HEIGHT_PX;
                col_div = col_div.child(
                    div()
                        .absolute()
                        .top(px(y))
                        .left(px(0.0))
                        .right(px(0.0))
                        .h(px(1.0))
                        .bg(theme.border_subtle),
                );
            }

            // Capture exact painted window-space column bounds (scroll/offset/zoom accurate!).
            {
                let inter_bounds = interaction.clone();
                col_div = col_div.child(
                    canvas(
                        move |bounds, _window, _cx| {
                            inter_bounds
                                .borrow_mut()
                                .record_col_bounds(panel_id, col_u8, bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                );
            }

            // Click/drag empty slot to create a 15-min snapped event.
            if interactive {
                let inter_down = interaction.clone();
                let inter_move = interaction.clone();
                let date_down = day_date.clone();
                let date_move = day_date.clone();
                col_div = col_div
                    .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                        let mut st = inter_down.borrow_mut();
                        let local_y = st.local_y_for_col(panel_id, col_u8, ev.position.y);
                        let start_min = CalendarInteractionState::snap_y_floor_15min(local_y);
                        st.begin_create_at(
                            panel_id,
                            col_u8,
                            date_down.clone(),
                            start_min,
                            Some(local_y),
                        );
                        drop(st);
                        window.refresh();
                        cx.stop_propagation();
                    })
                    .on_mouse_move(move |ev, window, cx| {
                        let mut st = inter_move.borrow_mut();
                        if st
                            .active_drag
                            .as_ref()
                            .is_some_and(|d| d.panel_id == panel_id)
                        {
                            if ev.pressed_button != Some(MouseButton::Left) {
                                if st.cancel_drag() {
                                    drop(st);
                                    window.refresh();
                                }
                                return;
                            }
                            let local_y = st.local_y_for_col(panel_id, col_u8, ev.position.y);
                            if st.update_drag_pointer(col_u8, &date_move, local_y) {
                                drop(st);
                                window.refresh();
                                let _ = cx;
                            }
                        }
                    });
            }

            // Event Blocks inside this day column
            for (bi, blk) in col_blocks.iter().enumerate() {
                let top_px = (blk.start_min as f32 / 60.0) * GRID_HOUR_HEIGHT_PX;
                let dur_mins = blk.end_min.saturating_sub(blk.start_min).max(15);
                let height_px = ((dur_mins as f32 / 60.0) * GRID_HOUR_HEIGHT_PX).max(20.0);
                let lanes = blk.lane_count.max(1) as f32;
                let left_pct = (blk.lane as f32) / lanes;
                let width_pct = 1.0 / lanes;

                let ev_id_click = blk.event_id.clone();
                let ev_id_drag = blk.event_id.clone();
                let ev_id_resize = blk.event_id.clone();
                let on_click_ev = on_event.clone();
                let inter_move_start = interaction.clone();
                let inter_resize_start = interaction.clone();
                let date_drag = day_date.clone();
                let date_resize = day_date.clone();
                let blk_start = blk.start_min;
                let blk_end = blk.end_min;
                let can_drag = blk.can_drag;

                let blk_title_drag = blk.title.clone();
                let blk_title_resize = blk.title.clone();
                let is_being_dragged = active_drag.as_ref().is_some_and(|d| {
                    d.has_moved
                        && match &d.kind {
                            ActiveGridDragKind::Move { event_id, .. }
                            | ActiveGridDragKind::ResizeEnd { event_id, .. } => {
                                event_id == &blk.event_id
                            }
                            ActiveGridDragKind::Create { .. } => false,
                        }
                });

                let block_bg = if blk.is_selected {
                    theme.ink
                } else if blk.is_draft {
                    theme.ink.opacity(0.07)
                } else if blk.is_transparent || blk.is_primary_cal {
                    theme.panel_focused_bg
                } else {
                    theme.inset_bg
                };
                let rail_color = if blk.is_selected {
                    theme.panel_focused_bg
                } else if blk.is_draft || blk.is_primary_cal {
                    theme.ink
                } else {
                    theme.ink_muted
                };

                let mut card = div()
                    .id(SharedString::from(format!("{bid}-blk-{col_idx}-{bi}")))
                    .absolute()
                    .top(px(top_px))
                    .left(relative(left_pct))
                    .w(relative(width_pct))
                    .h(px(height_px))
                    .px(px(2.0))
                    .pb(px(2.0))
                    .when(is_being_dragged, |d| d.opacity(0.32))
                    .child(
                        div()
                            .w_full()
                            .h_full()
                            .rounded(px(5.0))
                            .bg(block_bg)
                            .when(blk.is_draft, |d| d.border_2().border_color(theme.ink))
                            .when(!blk.is_draft, |d| {
                                d.border_1().border_color(if blk.is_selected {
                                    theme.ink
                                } else {
                                    theme.border
                                })
                            })
                            .overflow_hidden()
                            .flex()
                            .flex_row()
                            .when(interactive && allow_hover && !blk.is_selected, |d| {
                                d.hover(|s| s.border_color(theme.border_focused))
                            })
                            // Left monochrome calendar rail
                            .child(div().w(px(3.0)).h_full().flex_none().bg(rail_color))
                            // Event body
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(5.0))
                                    .py(px(2.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.0))
                                            .min_w_0()
                                            .when(blk.needs_reply, |d| {
                                                d.child(
                                                    div()
                                                        .w(px(5.0))
                                                        .h(px(5.0))
                                                        .flex_none()
                                                        .rounded(px(99.0))
                                                        .bg(theme.signal),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(11.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(if blk.is_selected {
                                                        theme.panel_focused_bg
                                                    } else if blk.declined {
                                                        theme.ink_muted
                                                    } else {
                                                        theme.ink
                                                    })
                                                    .child(sanitize_single_line(&blk.title)),
                                            ),
                                    )
                                    .when(height_px >= 34.0, |d| {
                                        let sub = if let Some(ref vp) = blk.video_provider {
                                            format!("{} · {}", blk.time_label, vp)
                                        } else {
                                            blk.time_label.clone()
                                        };
                                        d.child(
                                            div()
                                                .truncate()
                                                .font_family(FONT_MONO)
                                                .text_size(px(9.5))
                                                .text_color(if blk.is_selected {
                                                    theme.panel_focused_bg.opacity(0.78)
                                                } else {
                                                    theme.ink_muted
                                                })
                                                .child(sanitize_single_line(&sub)),
                                        )
                                    }),
                            ),
                    );

                if interactive {
                    card = card
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                            cx.stop_propagation();
                            on_click_ev(
                                BlockEvent::CalendarSelectEvent {
                                    panel_id,
                                    event_id: ev_id_click.clone(),
                                },
                                window,
                                cx,
                            );
                            if can_drag {
                                let mut st = inter_move_start.borrow_mut();
                                let local_y = st.local_y_for_col(panel_id, col_u8, ev.position.y);
                                let grab_min = CalendarInteractionState::snap_y_to_15min(local_y);
                                st.begin_move(
                                    panel_id,
                                    ev_id_drag.clone(),
                                    col_u8,
                                    date_drag.clone(),
                                    blk_start,
                                    blk_end,
                                    grab_min,
                                    Some(local_y),
                                );
                                st.set_active_drag_label(blk_title_drag.clone());
                            }
                        });
                    if can_drag && height_px >= 24.0 {
                        // Bottom 6px duration resize handle
                        card = card.child(
                            div()
                                .id(SharedString::from(format!("{bid}-rsz-{col_idx}-{bi}")))
                                .absolute()
                                .bottom(px(0.0))
                                .left(px(4.0))
                                .right(px(4.0))
                                .h(px(6.0))
                                .cursor_ns_resize()
                                .on_mouse_down(MouseButton::Left, move |ev, _window, cx| {
                                    cx.stop_propagation();
                                    let mut st = inter_resize_start.borrow_mut();
                                    let local_y =
                                        st.local_y_for_col(panel_id, col_u8, ev.position.y);
                                    st.begin_resize(
                                        panel_id,
                                        ev_id_resize.clone(),
                                        col_u8,
                                        date_resize.clone(),
                                        blk_start,
                                        blk_end,
                                        Some(local_y),
                                    );
                                    st.set_active_drag_label(blk_title_resize.clone());
                                }),
                        );
                    }
                }

                col_div = col_div.child(card);
            }

            // Live 15-min snapped drag ghost overlay:
            // - Create shows immediately on mouse-down (`New Event` + snapped time & duration)
            // - Move / Resize shows as soon as pointer passes the 6px activation threshold
            if let Some(ref drag) = active_drag
                && drag.col == col_u8
                && (matches!(drag.kind, ActiveGridDragKind::Create { .. }) || drag.has_moved)
            {
                let dur = drag.end_min.saturating_sub(drag.start_min).max(15);
                let g_top = (drag.start_min as f32 / 60.0) * GRID_HOUR_HEIGHT_PX;
                let g_h = ((dur as f32 / 60.0) * GRID_HOUR_HEIGHT_PX).max(20.0);
                let dur_label = if dur >= 60 {
                    let h = dur / 60;
                    let m = dur % 60;
                    if m == 0 {
                        format!("{h}h")
                    } else {
                        format!("{h}h {m}m")
                    }
                } else {
                    format!("{dur}m")
                };
                let ghost_title = if drag.label.trim().is_empty() {
                    "New Event".to_string()
                } else {
                    drag.label.clone()
                };
                let time_line = format!(
                    "{} – {} · {dur_label}",
                    format_hm(drag.start_min),
                    format_hm(drag.end_min)
                );
                col_div = col_div.child(
                    div()
                        .absolute()
                        .top(px(g_top))
                        .left(px(2.0))
                        .right(px(2.0))
                        .h(px(g_h))
                        .rounded(px(5.0))
                        .bg(theme.ink.opacity(0.09))
                        .border_2()
                        .border_color(theme.ink)
                        .overflow_hidden()
                        .flex()
                        .flex_row()
                        .child(div().w(px(3.0)).h_full().flex_none().bg(theme.ink))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px(px(5.0))
                                .py(px(2.0))
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.ink)
                                        .child(sanitize_single_line(&ghost_title)),
                                )
                                .when(g_h >= 32.0, |d| {
                                    d.child(
                                        div()
                                            .truncate()
                                            .font_family(FONT_MONO)
                                            .text_size(px(9.5))
                                            .text_color(theme.ink_secondary)
                                            .child(time_line),
                                    )
                                }),
                        ),
                );
            }

            // Surgical Vermilion live Now-Line ONLY on today's column!
            if model.now_col == Some(col_u8)
                && let Some(now_m) = model.now_min
            {
                let now_y = (now_m as f32 / 60.0) * GRID_HOUR_HEIGHT_PX;
                col_div = col_div.child(
                    div()
                        .absolute()
                        .top(px(now_y - 3.0))
                        .left(px(-3.0))
                        .right(px(0.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(
                            div()
                                .w(px(7.0))
                                .h(px(7.0))
                                .flex_none()
                                .rounded(px(99.0))
                                .bg(theme.alert),
                        )
                        .child(div().flex_1().h(px(1.5)).bg(theme.alert)),
                );
            }

            col_div
        }));

    root = root.child(
        div()
            .w_full()
            .flex()
            .flex_row()
            .items_start()
            .child(hour_gutter)
            .child(columns_el),
    );

    root.into_any_element()
}

// =============================================================================
// 2. MonthGrid Brick Renderer (6-Week Monday-First Matrix)
// =============================================================================

#[allow(clippy::too_many_arguments)]
pub fn render_month_grid<F>(
    panel_id: PanelId,
    bid: &str,
    model: &MonthGridModel,
    is_panel_focused: bool,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    filter_cursor: &SharedCursor,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let show_filter = model.filter_focused || !model.filter_text.is_empty();
    let mut root = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.0));

    if show_filter {
        let is_active = model.filter_focused && is_panel_focused && interactive;
        let on_focus = on_event.clone();
        let on_clear = on_event.clone();
        root = root.child(
            div()
                .id(SharedString::from(format!("{bid}-mo-filter")))
                .h(px(30.0))
                .px(px(10.0))
                .rounded(px(7.0))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(if is_active {
                    theme.border_focused
                } else {
                    theme.border_subtle
                })
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .when(interactive, |d| {
                    d.cursor_text().on_mouse_down(
                        MouseButton::Left,
                        move |_, window, cx| {
                            cx.stop_propagation();
                            on_focus(BlockEvent::CalendarFocusFilter { panel_id }, window, cx);
                        },
                    )
                })
                .child(if interactive {
                    EditableText::new(
                        format!("{bid}-mo-flt-ed"),
                        model.filter_text.clone(),
                        Some(SharedString::from("Filter @calendar: @with: @video…")),
                        filter_cursor.clone(),
                        is_active,
                        theme.text_selection_bg,
                        theme.ink,
                        theme.ink_muted,
                    )
                    .into_any_element()
                } else {
                    model.filter_text.clone().into_any_element()
                })
                .when(!model.filter_text.is_empty() && interactive, |d| {
                    d.child(
                        div()
                            .id(SharedString::from(format!("{bid}-mo-flt-clr")))
                            .text_size(px(11.0))
                            .text_color(theme.ink_muted)
                            .cursor_pointer()
                            .on_click(move |_, window, cx| {
                                on_clear(BlockEvent::CalendarClearFilter { panel_id }, window, cx);
                            })
                            .child("×"),
                    )
                }),
        );
    }

    if !model.status_line.is_empty() {
        root = root.child(
            div()
                .font_family(FONT_MONO)
                .text_size(px(10.5))
                .text_color(theme.ink_muted)
                .child(sanitize_single_line(&model.status_line)),
        );
    }

    // Weekday header row (Monday first)
    root = root.child(
        div()
            .w_full()
            .flex()
            .flex_row()
            .border_b_1()
            .border_color(theme.border)
            .pb(px(4.0))
            .children(["MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN"].map(|wd| {
                div()
                    .flex_1()
                    .text_center()
                    .font_family(FONT_MONO)
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.ink_muted)
                    .child(wd)
            })),
    );

    // 6 weeks x 7 days
    let mut grid = div()
        .w_full()
        .flex()
        .flex_col()
        .border_l_1()
        .border_t_1()
        .border_color(theme.border_subtle);

    for (week_idx, week) in model.cells.chunks(7).enumerate() {
        let mut row = div().w_full().flex().flex_row();
        for (day_idx, cell) in week.iter().enumerate() {
            let cell_date = cell.date.clone();
            let on_day = on_event.clone();
            let mut cell_div = div()
                .id(SharedString::from(format!("{bid}-mc-{week_idx}-{day_idx}")))
                .flex_1()
                .min_w_0()
                .min_h(px(88.0))
                .p(px(5.0))
                .border_r_1()
                .border_b_1()
                .border_color(theme.border_subtle)
                .bg(if cell.is_selected {
                    theme.cursor_bg
                } else if !cell.in_month {
                    theme.inset_bg.opacity(0.65)
                } else if cell.is_weekend {
                    theme.inset_bg.opacity(0.35)
                } else {
                    theme.panel_focused_bg
                })
                .flex()
                .flex_col()
                .gap(px(3.0))
                .when(interactive, |d| {
                    d.cursor_pointer()
                        .when(allow_hover && !cell.is_selected, |h| {
                            h.hover(|s| s.bg(theme.hover_bg))
                        })
                        .on_click(move |_, window, cx| {
                            on_day(
                                BlockEvent::CalendarSelectDate {
                                    panel_id,
                                    date: cell_date.clone(),
                                },
                                window,
                                cx,
                            );
                        })
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(99.0))
                                .bg(if cell.is_today {
                                    theme.ink
                                } else {
                                    gpui::transparent_black()
                                })
                                .font_family(FONT_MONO)
                                .text_size(px(10.5))
                                .font_weight(if cell.is_today {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if cell.is_today {
                                    theme.panel_focused_bg
                                } else if !cell.in_month {
                                    theme.ink_muted
                                } else {
                                    theme.ink
                                })
                                .child(cell.day_num.to_string()),
                        ),
                );

            for (ci, chip) in cell.events.iter().enumerate() {
                let ev_id = chip.event_id.clone();
                let on_chip = on_event.clone();
                let label = if chip.time_prefix.is_empty() {
                    chip.title.clone()
                } else {
                    format!("{} {}", chip.time_prefix, chip.title)
                };
                cell_div = cell_div.child(
                    div()
                        .id(SharedString::from(format!(
                            "{bid}-mch-{week_idx}-{day_idx}-{ci}"
                        )))
                        .w_full()
                        .px(px(4.0))
                        .py(px(1.5))
                        .rounded(px(3.0))
                        .bg(if chip.is_selected {
                            theme.ink
                        } else {
                            theme.inset_bg
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(3.0))
                        .overflow_hidden()
                        .when(interactive, |d| {
                            d.cursor_pointer().on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                on_chip(
                                    BlockEvent::CalendarSelectEvent {
                                        panel_id,
                                        event_id: ev_id.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            })
                        })
                        .when(chip.needs_reply, |d| {
                            d.child(
                                div()
                                    .w(px(4.5))
                                    .h(px(4.5))
                                    .flex_none()
                                    .rounded(px(99.0))
                                    .bg(theme.signal),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(10.5))
                                .text_color(if chip.is_selected {
                                    theme.panel_focused_bg
                                } else if chip.declined {
                                    theme.ink_muted
                                } else {
                                    theme.ink
                                })
                                .child(sanitize_single_line(&label)),
                        ),
                );
            }

            if cell.overflow_count > 0 {
                cell_div = cell_div.child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(9.5))
                        .text_color(theme.ink_muted)
                        .child(format!("+{} more", cell.overflow_count)),
                );
            }

            row = row.child(cell_div);
        }
        grid = grid.child(row);
    }

    root = root.child(grid);
    root.into_any_element()
}

// =============================================================================
// 3. TimeTracks Brick Renderer (`Find a Time` Multi-Account FreeBusy)
// =============================================================================

#[allow(clippy::too_many_arguments)]
pub fn render_time_tracks<F>(
    panel_id: PanelId,
    bid: &str,
    model: &TimeTracksModel,
    interactive: bool,
    allow_hover: bool,
    theme: &Theme,
    interaction: &SharedCalendarInteraction,
    on_event: F,
) -> AnyElement
where
    F: Fn(BlockEvent, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
{
    let win_start = model.window_start_min;
    let win_end = model.window_end_min.max(win_start.saturating_add(60));
    let win_span = (win_end - win_start) as f32;

    let sel_left_pct = ((model.selected_start_min.saturating_sub(win_start)) as f32 / win_span)
        .clamp(0.0, 1.0);
    // Guard against `1.0 - sel_left_pct < 0.02` (e.g. 07:00-22:00 window selecting 21:45 for 15m):
    // `f32::clamp(min, max)` panics whenever `min > max`!
    let max_sel_w = (1.0 - sel_left_pct).max(0.0);
    let sel_width_pct = ((model.duration_mins.max(15) as f32) / win_span)
        .min(max_sel_w)
        .max(max_sel_w.min(0.02));

    let hovered_busy = interaction
        .borrow()
        .hovered_busy
        .clone()
        .filter(|(pid, _, _)| *pid == panel_id);

    let mut root = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(10.0));

    // Coverage summary + staleness warning
    root = root.child(
        div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(11.0))
                            .text_color(theme.ink_secondary)
                            .child(format!(
                                "{} · {} – {} ({}) · {}",
                                model.date,
                                format_hm(model.selected_start_min),
                                format_hm(model.selected_start_min + model.duration_mins),
                                short_tz_label(&model.display_zone),
                                model.coverage_summary
                            )),
                    )
                    .when(model.loading, |d| {
                        d.child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(10.5))
                                .text_color(theme.ink_muted)
                                .child("Checking Google FreeBusy…"),
                        )
                    }),
            )
            .when(model.stale, |d| {
                d.child(
                    div()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(theme.alert_soft)
                        .text_size(px(11.5))
                        .text_color(theme.alert)
                        .child("Availability is older than 5 minutes — refresh before committing."),
                )
            })
            .when(!model.overlap_warnings.is_empty(), |d| {
                d.child(
                    div()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(theme.inset_bg)
                        .border_l_2()
                        .border_color(theme.ink)
                        .text_size(px(11.5))
                        .text_color(theme.ink)
                        .child(model.overlap_warnings.join(" · ")),
                )
            }),
    );

    // Hour ruler
    let start_hour = win_start / 60;
    let end_hour = win_end.div_ceil(60);
    let mut ruler = div().flex_1().h(px(16.0)).relative();
    for h in start_hour..=end_hour {
        let m = (h * 60).clamp(win_start, win_end);
        let pct = (m - win_start) as f32 / win_span;
        if pct <= 0.94 {
            ruler = ruler.child(
                div()
                    .absolute()
                    .left(relative(pct))
                    .top(px(0.0))
                    .font_family(FONT_MONO)
                    .text_size(px(9.5))
                    .text_color(theme.ink_muted)
                    .child(format!("{h:02}")),
            );
        }
    }
    root = root.child(
        div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(div().w(px(138.0)).flex_none())
            .child(ruler),
    );

    // Participant tracks (`You` + every guest)
    let mut track_list = div().w_full().flex().flex_col().gap(px(6.0));
    for (ti, track) in model.tracks.iter().enumerate() {
        let is_unknown = track.coverage != TrackCoverage::Checked;
        let track_bg = match track.coverage {
            TrackCoverage::Checked => theme.inset_bg,
            TrackCoverage::Unknown => theme.alert_soft.opacity(0.45),
            TrackCoverage::Error => theme.alert_soft,
        };
        let mut bar = div()
            .id(SharedString::from(format!("{bid}-tr-{ti}")))
            .flex_1()
            .min_w_0()
            .h(px(30.0))
            .rounded(px(6.0))
            .bg(track_bg)
            .border_1()
            .border_color(if is_unknown {
                theme.alert.opacity(0.45)
            } else {
                theme.border_subtle
            })
            .relative()
            .overflow_hidden();

        // Capture exact painted bar bounds so clicking or dragging anywhere on any track scrubs
        // the selected 15-minute slot across the full window (not limited to the 8 suggestion pills!).
        {
            let inter_tb = interaction.clone();
            bar = bar.child(
                canvas(
                    move |bounds, _window, _cx| {
                        inter_tb
                            .borrow_mut()
                            .record_track_bar_bounds(panel_id, bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        }
        if interactive {
            let inter_down = interaction.clone();
            let inter_move = interaction.clone();
            let inter_up = interaction.clone();
            let on_down = on_event.clone();
            let on_move = on_event.clone();
            let dur_m = model.duration_mins;
            bar = bar
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                    cx.stop_propagation();
                    let mut st = inter_down.borrow_mut();
                    st.track_scrubbing = Some(panel_id);
                    if let Some(snapped) = st.snapped_min_for_track_x(
                        panel_id,
                        ev.position.x,
                        win_start,
                        win_end,
                        dur_m,
                    ) {
                        st.last_track_scrub_min = Some(snapped);
                        drop(st);
                        on_down(
                            BlockEvent::CalendarTracksSelectSlot {
                                panel_id,
                                start_min: snapped,
                                duration_mins: dur_m,
                            },
                            window,
                            cx,
                        );
                    }
                })
                .on_mouse_move(move |ev, window, cx| {
                    let mut st = inter_move.borrow_mut();
                    if st.track_scrubbing != Some(panel_id) {
                        return;
                    }
                    if let Some(snapped) = st.snapped_min_for_track_x(
                        panel_id,
                        ev.position.x,
                        win_start,
                        win_end,
                        dur_m,
                    ) && st.last_track_scrub_min != Some(snapped)
                    {
                        st.last_track_scrub_min = Some(snapped);
                        drop(st);
                        on_move(
                            BlockEvent::CalendarTracksSelectSlot {
                                panel_id,
                                start_min: snapped,
                                duration_mins: dur_m,
                            },
                            window,
                            cx,
                        );
                    }
                })
                .on_mouse_up(MouseButton::Left, move |_, _window, _cx| {
                    let mut st = inter_up.borrow_mut();
                    if st.track_scrubbing == Some(panel_id) {
                        st.track_scrubbing = None;
                        st.last_track_scrub_min = None;
                    }
                });
        }

        // Render KNOWN busy blocks on both Checked tracks AND partial-error tracks (`Error` with
        // busy periods from healthy calendars) so known meetings are NEVER hidden!
        if !track.busy.is_empty() {
            for (bi, blk) in track.busy.iter().enumerate() {
                if blk.end_min <= win_start || blk.start_min >= win_end {
                    continue;
                }
                let s = blk.start_min.clamp(win_start, win_end);
                let e = blk.end_min.clamp(s.saturating_add(1), win_end);
                let l_pct = (s - win_start) as f32 / win_span;
                let w_pct = ((e - s) as f32 / win_span).max(0.01);
                let blk_hover = blk.clone();
                let track_label = track.label.clone();
                let inter_hover = interaction.clone();

                bar = bar.child(
                    div()
                        .id(SharedString::from(format!("{bid}-tb-{ti}-{bi}")))
                        .absolute()
                        .top(px(3.0))
                        .bottom(px(3.0))
                        .left(relative(l_pct))
                        .w(relative(w_pct))
                        .rounded(px(4.0))
                        .bg(theme.ink.opacity(0.22))
                        .border_1()
                        .border_color(theme.ink.opacity(0.40))
                        .px(px(4.0))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .when(interactive, |d| {
                            d.on_hover(move |hovered, window, _cx| {
                                let changed = if *hovered {
                                    inter_hover.borrow_mut().set_hovered_busy(Some((
                                        panel_id,
                                        track_label.clone(),
                                        blk_hover.clone(),
                                    )))
                                } else {
                                    inter_hover.borrow_mut().set_hovered_busy(None)
                                };
                                if changed {
                                    window.refresh();
                                }
                            })
                        })
                        .child(
                            div()
                                .truncate()
                                .text_size(px(9.5))
                                .text_color(theme.ink)
                                .child(sanitize_single_line(&blk.title)),
                        ),
                );
            }
        }
        if is_unknown && track.busy.is_empty() {
            bar = bar.child(
                div()
                    .w_full()
                    .h_full()
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .font_family(FONT_MONO)
                    .text_size(px(10.0))
                    .text_color(theme.alert)
                    .child(if track.coverage == TrackCoverage::Error {
                        "Error — availability unknown"
                    } else {
                        "Unknown — not checked"
                    }),
            );
        }

        // Selected candidate meeting window outline across all tracks
        bar = bar.child(
            div()
                .absolute()
                .top(px(1.0))
                .bottom(px(1.0))
                .left(relative(sel_left_pct))
                .w(relative(sel_width_pct))
                .rounded(px(4.0))
                .bg(theme.ink.opacity(0.08))
                .border_2()
                .border_color(theme.ink),
        );

        let label_title = if track.optional {
            format!("{} (opt)", track.label)
        } else {
            track.label.clone()
        };
        track_list = track_list.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(138.0))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.ink)
                                .child(sanitize_single_line(&label_title)),
                        )
                        .child(
                            div()
                                .truncate()
                                .font_family(FONT_MONO)
                                .text_size(px(9.5))
                                .text_color(if is_unknown {
                                    theme.alert
                                } else {
                                    theme.ink_muted
                                })
                                .child(sanitize_single_line(&track.detail)),
                        ),
                )
                .child(bar),
        );
    }
    root = root.child(track_list);

    // Hover busy-block details card (non-blocking, crisp monochrome)
    if let Some((_, who, blk)) = hovered_busy {
        let loc_suffix = if blk.location.is_empty() {
            String::new()
        } else {
            format!(" · {}", blk.location)
        };
        root = root.child(
            div()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(theme.inset_bg)
                .border_1()
                .border_color(theme.border)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.ink)
                        .child(format!(
                            "{who}: {}{loc_suffix}",
                            if blk.is_private { "Busy (private)" } else { &blk.title }
                        )),
                )
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(10.5))
                        .text_color(theme.ink_muted)
                        .child(format!("{} · {}", blk.time_label, blk.calendar_label)),
                ),
        );
    }

    // Clickable 15-min snapped open slot suggestions
    if !model.suggestions.is_empty() {
        root = root.child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.ink_muted)
                        .child("SUGGESTED OPEN SLOTS"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(model.suggestions.iter().enumerate().map(|(si, slot)| {
                            let s_min = slot.start_min;
                            let dur = slot.end_min.saturating_sub(slot.start_min).max(15);
                            let on_slot = on_event.clone();
                            let label = if slot.all_checked {
                                slot.label.clone()
                            } else {
                                format!("{} · partial", slot.label)
                            };
                            div()
                                .id(SharedString::from(format!("{bid}-slot-{si}")))
                                .px(px(9.0))
                                .py(px(4.5))
                                .rounded(px(6.0))
                                .bg(if slot.is_selected {
                                    theme.ink
                                } else {
                                    theme.panel_focused_bg
                                })
                                .border_1()
                                .border_color(if slot.is_selected {
                                    theme.ink
                                } else {
                                    theme.border
                                })
                                .font_family(FONT_MONO)
                                .text_size(px(11.0))
                                .text_color(if slot.is_selected {
                                    theme.panel_focused_bg
                                } else {
                                    theme.ink
                                })
                                .when(interactive, |d| {
                                    d.cursor_pointer()
                                        .when(allow_hover && !slot.is_selected, |h| {
                                            h.hover(|s| s.border_color(theme.border_focused))
                                        })
                                        .on_click(move |_, window, cx| {
                                            on_slot(
                                                BlockEvent::CalendarTracksSelectSlot {
                                                    panel_id,
                                                    start_min: s_min,
                                                    duration_mins: dur,
                                                },
                                                window,
                                                cx,
                                            );
                                        })
                                })
                                .child(label)
                        })),
                ),
        );
    }

    root.into_any_element()
}

fn short_tz_label(zone: &str) -> String {
    zone.rsplit('/').next().unwrap_or(zone).replace('_', " ")
}
