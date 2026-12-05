//! Terminal panel coordination methods on `ShellState`.

use crate::apps::PanelState;
use crate::panel::PanelId;
use crate::terminal_model::{TerminalExcerpt, TerminalMountSpec, TerminalRuntimeMeta};

use super::ShellState;

impl ShellState {
    /// Sets whether local PTY terminals are available on this platform (`true` on macOS, `false` on Android).
    pub fn set_terminal_supported(&mut self, supported: bool) {
        self.store.terminal_supported = supported;
    }

    /// Injects the host user's home directory once at boot so `superapp-core` formats `~` paths
    /// purely without calling `std::env::var`.
    pub fn set_home_dir(&mut self, home: Option<String>) {
        self.store.home_dir = home.filter(|h| !h.trim().is_empty());
    }

    /// True if the currently focused panel is a desktop-supported live Terminal panel.
    pub fn focused_panel_is_terminal(&self) -> bool {
        self.store.terminal_supported
            && self
                .focused_panel_id()
                .and_then(|pid| self.panels.get(&pid))
                .is_some_and(|p| matches!(p.state, PanelState::Terminal { .. }))
    }

    /// Returns `(panel_id, session_id)` if the currently focused panel is a desktop-supported Terminal.
    pub fn focused_terminal_session(&self) -> Option<(PanelId, String)> {
        if !self.store.terminal_supported {
            return None;
        }
        let pid = self.focused_panel_id()?;
        let PanelState::Terminal { session_id, .. } = &self.panels.get(&pid)?.state else {
            return None;
        };
        Some((pid, session_id.clone()))
    }

    /// True when the focused panel is a Terminal whose inline Find bar currently owns keyboard focus.
    pub fn focused_terminal_find_focused(&self) -> bool {
        self.focused_panel_id()
            .and_then(|pid| self.panels.get(&pid))
            .is_some_and(|p| {
                matches!(
                    p.state,
                    PanelState::Terminal {
                        find_open: true,
                        find_focused: true,
                        ..
                    }
                )
            })
    }

    /// Returns every mounted Terminal panel across all Loci for `TerminalHost` reconciliation.
    pub fn open_terminal_mounts(&self) -> Vec<TerminalMountSpec> {
        if !self.store.terminal_supported {
            return Vec::new();
        }
        let mut mounts = Vec::new();
        for locus in &self.loci {
            for (_, h) in locus.all_hierarchies() {
                for &pid in &h.panels {
                    if let Some(inst) = self.panels.get(&pid)
                        && let PanelState::Terminal {
                            session_id, cwd, ..
                        } = &inst.state
                    {
                        mounts.push(TerminalMountSpec {
                            panel_id: pid,
                            session_id: session_id.clone(),
                            cwd: cwd.clone(),
                        });
                    }
                }
            }
        }
        mounts
    }

    /// Hydrates live metadata from desktop `TerminalHost`. Returns `true` if any visible UI field changed.
    /// Ignores updates for sessions that are no longer mounted in any open panel.
    pub fn sync_terminal_metadata(&mut self, mut meta: TerminalRuntimeMeta) -> bool {
        let mut mounted = false;
        let live_cwd = (!meta.cwd.trim().is_empty() && meta.cwd != "~").then(|| meta.cwd.clone());
        for inst in self.panels.values_mut() {
            if let PanelState::Terminal {
                session_id, cwd, ..
            } = &mut inst.state
                && session_id == &meta.session_id
            {
                mounted = true;
                if let Some(ref dir) = live_cwd {
                    *cwd = Some(dir.clone());
                }
            }
        }
        if !mounted {
            return false;
        }
        // Preserve any previously attached context excerpt unless explicitly replaced.
        if meta.context_excerpt.is_none()
            && let Some(prev) = self.store.terminals.get(&meta.session_id)
        {
            meta.context_excerpt = prev.context_excerpt.clone();
        }
        let changed = self
            .store
            .terminals
            .get(&meta.session_id)
            .is_none_or(|prev| !prev.visual_eq(&meta));
        self.store.terminals.insert(meta.session_id.clone(), meta);
        changed
    }

    /// Stores a fresh bounded context excerpt right before `Cmd+I` / `Shift+Cmd+I` / `Shift+Cmd+A`.
    pub fn set_terminal_context_excerpt(
        &mut self,
        session_id: &str,
        excerpt: Option<TerminalExcerpt>,
    ) {
        let entry = self
            .store
            .terminals
            .entry(session_id.to_string())
            .or_insert_with(|| TerminalRuntimeMeta::initial(session_id, None));
        entry.context_excerpt = excerpt;
    }

    /// Raises and focuses the inline Find bar (`Cmd+F`), returning `(session_id, existing_query)`.
    pub fn terminal_open_find(&mut self, panel_id: PanelId) -> Option<(String, String)> {
        let PanelState::Terminal {
            session_id,
            find_open,
            find_query,
            find_focused,
            ..
        } = &mut self.panels.get_mut(&panel_id)?.state
        else {
            return None;
        };
        *find_open = true;
        *find_focused = true;
        Some((session_id.clone(), find_query.clone()))
    }

    /// Closes the inline Find bar (`Esc` while Find focused), returning `session_id`.
    pub fn terminal_close_find(&mut self, panel_id: PanelId) -> Option<String> {
        let PanelState::Terminal {
            session_id,
            find_open,
            find_focused,
            ..
        } = &mut self.panels.get_mut(&panel_id)?.state
        else {
            return None;
        };
        if !*find_open {
            return None;
        }
        *find_open = false;
        *find_focused = false;
        Some(session_id.clone())
    }

    /// Returns keyboard focus to the terminal grid while keeping the Find bar open.
    pub fn terminal_blur_find(&mut self, panel_id: PanelId) -> bool {
        let Some(PanelState::Terminal { find_focused, .. }) =
            self.panels.get_mut(&panel_id).map(|p| &mut p.state)
        else {
            return false;
        };
        if *find_focused {
            *find_focused = false;
            true
        } else {
            false
        }
    }

    /// Focuses the Find bar input when already open.
    pub fn terminal_focus_find(&mut self, panel_id: PanelId) -> bool {
        let Some(PanelState::Terminal {
            find_open,
            find_focused,
            ..
        }) = self.panels.get_mut(&panel_id).map(|p| &mut p.state)
        else {
            return false;
        };
        if *find_open && !*find_focused {
            *find_focused = true;
            true
        } else {
            false
        }
    }

    /// Updates the Find bar query string, returning `session_id` so host triggers search.
    pub fn terminal_set_find_query(&mut self, panel_id: PanelId, query: String) -> Option<String> {
        let PanelState::Terminal {
            session_id,
            find_query,
            ..
        } = &mut self.panels.get_mut(&panel_id)?.state
        else {
            return None;
        };
        *find_query = query;
        Some(session_id.clone())
    }

    /// Returns the Find query currently held on `panel_id`.
    pub fn terminal_find_query(&self, panel_id: PanelId) -> Option<&str> {
        let PanelState::Terminal { find_query, .. } = &self.panels.get(&panel_id)?.state else {
            return None;
        };
        Some(find_query.as_str())
    }

    /// Deterministic in-core demo command execution for `--headless` E2E verification.
    pub fn terminal_demo_submit(&mut self, panel_id: PanelId, command: &str) -> bool {
        let Some(PanelState::Terminal {
            session_id,
            demo_lines,
            demo_exited,
            ..
        }) = self.panels.get_mut(&panel_id).map(|p| &mut p.state)
        else {
            return false;
        };
        if *demo_exited {
            return false;
        }
        let cmd = command.trim();
        if let Some(last) = demo_lines.last_mut()
            && last == "$ "
        {
            *last = format!("$ {cmd}");
        } else {
            demo_lines.push(format!("$ {cmd}"));
        }
        if cmd == "exit" {
            *demo_exited = true;
            let meta = self
                .store
                .terminals
                .entry(session_id.clone())
                .or_insert_with(|| TerminalRuntimeMeta::initial(session_id.clone(), None));
            meta.finished = true;
            meta.status = Some("shell exited".into());
        } else if cmd == "clear" {
            demo_lines.clear();
            demo_lines.push("$ ".into());
        } else if let Some(rest) = cmd.strip_prefix("echo ") {
            demo_lines.push(rest.to_string());
            demo_lines.push("$ ".into());
        } else {
            demo_lines.push("demo: try echo, clear, or exit".into());
            demo_lines.push("$ ".into());
        }
        true
    }
}
