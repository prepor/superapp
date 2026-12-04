//! Lightweight true-monochrome modal sheets for Launcher, Context Inspector,
//! Navigational History, Help, and `Ctrl+Tab` MRU Locus Switcher.
//! (Overview is not a modal — it runs in `shell/workspace.rs` as a continuous GPU zoom canvas.)

mod context;
mod help;
mod history;
mod launcher;
mod switcher;

pub use context::render_context_inspector;
pub use help::render_help_overlay;
pub use history::render_history_overlay;
pub use launcher::{CachedLauncherRow, build_cached_launcher_rows, render_launcher};
pub use switcher::render_locus_switcher;

use gpui::{AnyElement, FontWeight, SharedString, Window, div, prelude::*, px};
use superapp_core::{LocusId, PanelId, PanelKey};

use crate::theme::Theme;

#[derive(Clone, Debug)]
pub enum OverlayAction {
    Close,
    LaunchMain(PanelKey),
    LaunchNewLocus(PanelKey),
    LaunchSidebar {
        key: PanelKey,
        focus_sidebar: bool,
    },
    SwitchExisting(PanelId),
    MoveExistingToSidebar(PanelId),
    ExtractExistingToLocus(PanelId),
    CopyContextMarkdown,
    JumpToInspectedPanel,
    JumpHistory(usize),
    HistoryBack,
    HistoryForward,
    OpenEffects {
        in_sidebar: bool,
    },
    OpenHistory,
    OpenContextInspector,
    HoverLocusSwitcher(LocusId),
    CommitLocusSwitcher(LocusId),
    CancelLocusSwitcher,
}

pub(super) fn mono_pill(
    id: String,
    label: &'static str,
    strong: bool,
    theme: &Theme,
    on_click: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .h(px(24.0))
        .px(px(9.0))
        .rounded(px(6.0))
        .bg(if strong { theme.ink } else { theme.inset_bg })
        .border_1()
        .border_color(if strong { theme.ink } else { theme.border })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if strong {
            theme.ink_inverse
        } else {
            theme.ink_secondary
        })
        .cursor_pointer()
        .hover(|s| s.opacity(0.8))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_click(window, cx);
        })
        .child(label)
        .into_any_element()
}
