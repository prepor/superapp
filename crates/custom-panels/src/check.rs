//! Headless custom panel verifier (`custom_panels.check`, exact equivalent of `herdr-app check`).
//!
//! Compiles the ES2023 module in QuickJS-NG, runs `init(props, cx)` with `checking() === true`,
//! runs `render(cx)` + `actions(cx)` + `context(cx)`, enforces structural/memory/CPU bounds,
//! and returns diagnostics + an indented debug tree without mutating `superapp.db`.

use std::path::Path;

use serde::Serialize;
use superapp_core::{CustomPanelCapability, CustomViewport};

use crate::engine::{QuickJsPanelVm, VmHostConfig};
use crate::snapshot_decode::format_debug_tree;

#[derive(Clone, Debug, Serialize)]
pub struct CheckPanelResult {
    pub ok: bool,
    pub title: String,
    pub brick_count: usize,
    pub node_count: usize,
    pub action_count: usize,
    pub diagnostics: Vec<String>,
    pub debug_tree: String,
}

#[allow(clippy::too_many_arguments)]
pub fn check_panel(
    db_path: &Path,
    slug: &str,
    arg: &str,
    title: &str,
    default_width: u8,
    code_js: &str,
    capabilities: &[CustomPanelCapability],
    allow_exec: bool,
) -> CheckPanelResult {
    let cfg = VmHostConfig {
        panel_id: 0,
        slug: slug.to_string(),
        arg: arg.to_string(),
        version: 0,
        title: if title.is_empty() {
            format!("custom.{slug}")
        } else {
            title.to_string()
        },
        default_width: default_width.clamp(4, 12),
        capabilities: capabilities.to_vec(),
        db_path: db_path.to_path_buf(),
        transient_kv: None,
        viewport: CustomViewport::default(),
        allow_exec,
        checking: true,
        shutdown_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        before_sql_hook: Default::default(),
    };

    let (vm, init_turn) = match QuickJsPanelVm::mount(cfg, code_js, 1) {
        Ok(res) => res,
        Err(err) => {
            return CheckPanelResult {
                ok: false,
                title: title.to_string(),
                brick_count: 0,
                node_count: 0,
                action_count: 0,
                diagnostics: vec![err],
                debug_tree: String::new(),
            };
        }
    };

    let render_res = vm.render_snapshot();
    vm.close();

    match render_res {
        Ok((decoded, _)) => {
            let mut diagnostics = init_turn.warnings;
            diagnostics.extend(decoded.warnings);
            CheckPanelResult {
                ok: true,
                title: decoded.snapshot.title.clone(),
                brick_count: decoded.snapshot.bricks.len(),
                node_count: decoded.node_count,
                action_count: decoded.snapshot.actions.len(),
                diagnostics,
                debug_tree: format_debug_tree(&decoded.snapshot),
            }
        }
        Err(err) => {
            let mut diagnostics = init_turn.warnings;
            diagnostics.push(err);
            CheckPanelResult {
                ok: false,
                title: title.to_string(),
                brick_count: 0,
                node_count: 0,
                action_count: 0,
                diagnostics,
                debug_tree: String::new(),
            }
        }
    }
}
