//! Agent-authored custom panels runtime powered by embedded non-JIT QuickJS-NG (`rquickjs`)
//! and unified `superapp.db` persistence.
//!
//! Shared identically by macOS Desktop (`crates/desktop`) and Samsung Galaxy Fold 8
//! (`crates/android-jni`).

pub mod check;
pub mod db;
pub mod engine;
pub mod guide;
pub mod host;
pub mod runtime;
pub mod snapshot_decode;

pub use check::{CheckPanelResult, check_panel};
pub use db::{
    CUSTOM_PANELS_APP_ID, CUSTOM_PANELS_SCHEMA_VERSION, CreateCustomPanelInput, CustomPanelsDb,
    UpdateCustomPanelInput, encode_caps_json, normalize_caps, parse_caps_json,
};
pub use guide::render_authoring_guide;
pub use runtime::{CustomPanelConfig, CustomPanelEngine, CustomPanelEvent};
pub use snapshot_decode::{DecodedSnapshot, format_debug_tree};

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use superapp_core::{
        CustomNodeKind, CustomPanelBrick, CustomPanelCapability, CustomPanelMountSpec,
        CustomViewport, Effect,
    };
    use tempfile::TempDir;

    #[test]
    fn check_panel_validates_happy_path_syntax_error_and_infinite_loop() {
        let dir = TempDir::new().unwrap();
        let db_path = superapp_storage::ensure_unified_db(dir.path()).unwrap();
        let _ = CustomPanelsDb::open(&db_path).unwrap();

        let good_js = r#"
import { View, header, col, metric, button } from "superapp/ui";
import { sql, checking } from "superapp";

export default class Good extends View {
  init(_props, _cx) {
    this.count = sql.query("SELECT COUNT(*) AS n FROM custom_panels").rows[0].n;
    this.wasChecking = checking();
  }
  render(_cx) {
    return [
      header("Good Panel"),
      col([
        metric({ label: "Panels", value: String(this.count) }),
        button("Ping", { onClick: (cx) => { this.count++; cx.notify(); } }),
      ], { gap: 8 }),
    ];
  }
}
"#;
        let res = check_panel(
            &db_path,
            "good",
            "",
            "Good",
            6,
            good_js,
            CustomPanelCapability::DEFAULT_SET,
            true,
        );
        assert!(res.ok, "expected ok, got diagnostics: {:?}", res.diagnostics);
        assert_eq!(res.title, "Good Panel");
        assert_eq!(res.brick_count, 2);
        assert!(res.debug_tree.contains("metric(Panels=0)"));

        // Syntax error gives structured failure.
        let bad = check_panel(
            &db_path,
            "bad",
            "",
            "Bad",
            6,
            "export default class Bad { render( { }",
            CustomPanelCapability::DEFAULT_SET,
            true,
        );
        assert!(!bad.ok);
        assert!(!bad.diagnostics.is_empty());

        // Infinite loop is cleanly aborted by the 500ms interrupt handler!
        let spin_js = r#"
import { View } from "superapp/ui";
export default class Spin extends View {
  render() { while (true) {} }
}
"#;
        let t0 = std::time::Instant::now();
        let spin = check_panel(
            &db_path,
            "spin",
            "",
            "Spin",
            6,
            spin_js,
            CustomPanelCapability::DEFAULT_SET,
            true,
        );
        assert!(!spin.ok);
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "interrupt handler must abort runaway loops promptly"
        );
    }

    #[test]
    fn engine_mounts_handles_callbacks_kv_isolation_and_atomic_hot_reload() {
        let dir = TempDir::new().unwrap();
        let eng = CustomPanelEngine::start(CustomPanelConfig::for_test(dir.path().to_path_buf(), true), || {})
            .unwrap();
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();

        let db = CustomPanelsDb::open(eng.db_path()).unwrap();
        db.create_panel(CreateCustomPanelInput {
            slug: "counter".into(),
            title: "Counter".into(),
            subtitle: "Stateful KV counter".into(),
            description: "".into(),
            kind_label: "Custom".into(),
            default_width: 5,
            launcher_visible: true,
            capabilities: vec![CustomPanelCapability::Kv, CustomPanelCapability::SqlRead],
            code_js: r#"
import { View, header, button, metric } from "superapp/ui";
import { kv } from "superapp";

export default class Counter extends View {
  init(_props, _cx) {
    this.n = kv.get("n") ?? 0;
  }
  render(_cx) {
    return [
      header("Counter"),
      metric({ label: "Value", value: String(this.n) }),
      button("Increment", {
        onClick: (cx) => {
          this.n += 1;
          kv.set("n", this.n);
          cx.notify();
        },
      }),
    ];
  }
}
"#
            .into(),
            note: "v1".into(),
        })
        .unwrap();

        eng.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 10,
            slug: "counter".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();

        let events = eng.drain_events();
        let snap1 = events
            .iter()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("initial snapshot missing");
        assert_eq!(snap1.title, "Counter");
        let btn_cb = snap1
            .bricks
            .iter()
            .find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match n.kind {
                    CustomNodeKind::Button { on_click, .. } => Some(on_click),
                    _ => None,
                },
                _ => None,
            })
            .expect("button callback missing");

        // Click button -> increments counter and persists to KV.
        eng.dispatch_effect(
            None,
            Effect::CustomPanelEvent {
                panel_id: 10,
                slug: "counter".into(),
                generation: snap1.generation,
                callback_id: btn_cb,
                payload_json: "{}".into(),
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let events2 = eng.drain_events();
        let snap2 = events2
            .iter()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("updated snapshot missing");
        let metric_val = snap2.bricks.iter().find_map(|b| match b {
            CustomPanelBrick::Custom(n) => match &n.kind {
                CustomNodeKind::Metric { value, .. } => Some(value.clone()),
                _ => None,
            },
            _ => None,
        });
        assert_eq!(metric_val.as_deref(), Some("1"));
        assert_eq!(db.kv_get("counter", "n").unwrap().as_deref(), Some("1"));

        // Rapid queued second event using previous render's `btn_cb` within SAME generation still works!
        eng.dispatch_effect(
            None,
            Effect::CustomPanelEvent {
                panel_id: 10,
                slug: "counter".into(),
                generation: snap1.generation,
                callback_id: btn_cb,
                payload_json: "{}".into(),
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let events2b = eng.drain_events();
        let snap2b = events2b
            .iter()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("second rapid click snapshot missing");
        let metric_val2 = snap2b.bricks.iter().find_map(|b| match b {
            CustomPanelBrick::Custom(n) => match &n.kind {
                CustomNodeKind::Metric { value, .. } => Some(value.clone()),
                _ => None,
            },
            _ => None,
        });
        assert_eq!(metric_val2.as_deref(), Some("2"));

        // Stale generation event is strictly dropped!
        eng.dispatch_effect(
            None,
            Effect::CustomPanelEvent {
                panel_id: 10,
                slug: "counter".into(),
                generation: snap1.generation + 999,
                callback_id: btn_cb,
                payload_json: "{}".into(),
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        assert!(
            eng.drain_events().is_empty(),
            "stale generation callback MUST be ignored"
        );

        // Atomic hot-reload with broken JS preserves last good snapshot bricks AND surfaces error!
        db.update_panel(UpdateCustomPanelInput {
            slug: "counter".into(),
            expected_version: None,
            title: None,
            subtitle: None,
            description: None,
            kind_label: None,
            default_width: None,
            launcher_visible: None,
            capabilities: None,
            code_js: Some("import { View } from 'superapp/ui'; export default class Broken extends View { render() { throw new Error('boom'); } }".into()),
            note: "broken".into(),
        })
        .unwrap();
        eng.notify_db_changed(Some("counter".into()), None);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let events3 = eng.drain_events();
        let snap_err = events3
            .iter()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("error snapshot missing");
        assert!(snap_err.error.as_deref().unwrap_or("").contains("boom"));
        assert_eq!(
            snap_err.bricks.len(),
            snap2.bricks.len(),
            "last good snapshot bricks must stay intact on failed hot-reload"
        );

        eng.shutdown();
    }

    #[test]
    fn exec_runs_on_macos_and_degrades_cleanly_on_android_mode() {
        let dir = TempDir::new().unwrap();

        // 1) Desktop macOS (`allow_exec = true`)
        let eng_mac = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), true),
            || {},
        )
        .unwrap();
        eng_mac.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng_mac.drain_events();

        let db = CustomPanelsDb::open(eng_mac.db_path()).unwrap();
        db.create_panel(CreateCustomPanelInput {
            slug: "echo_test".into(),
            title: "Echo".into(),
            subtitle: "".into(),
            description: "".into(),
            kind_label: "Custom".into(),
            default_width: 5,
            launcher_visible: true,
            capabilities: vec![CustomPanelCapability::Exec],
            code_js: r#"
import { View, header, metric, badge } from "superapp/ui";
import { exec, checking } from "superapp";

export default class Echo extends View {
  init(_props, cx) {
    this.out = "";
    this.avail = exec.available;
    if (!checking() && exec.available) {
      cx.spawn(async (cx) => {
        const r = await exec("/bin/echo", ["hello-superapp"]);
        this.out = r.stdout.trim();
        cx.notify();
      });
    }
  }
  render(_cx) {
    return [
      header("Echo"),
      this.avail ? metric({ label: "Out", value: this.out }) : badge("desktop-only"),
    ];
  }
}
"#
            .into(),
            note: "v1".into(),
        })
        .unwrap();

        eng_mac.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 20,
            slug: "echo_test".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng_mac.wait_idle(Duration::from_secs(5)).unwrap();
        let mac_events = eng_mac.drain_events();
        let mac_snap = mac_events
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("mac snapshot missing");
        let out_val = mac_snap.bricks.iter().find_map(|b| match b {
            CustomPanelBrick::Custom(n) => match &n.kind {
                CustomNodeKind::Metric { value, .. } => Some(value.clone()),
                _ => None,
            },
            _ => None,
        });
        assert_eq!(out_val.as_deref(), Some("hello-superapp"));
        assert!(
            mac_events
                .iter()
                .any(|e| matches!(e, CustomPanelEvent::Audit { op, ok: true, .. } if op == "exec")),
            "exec must emit an Audit entry for EffectLog"
        );
        eng_mac.shutdown();

        // 2) Android Fold 8 mode (`allow_exec = false`)
        let eng_android = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), false),
            || {},
        )
        .unwrap();
        eng_android.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng_android.drain_events();
        eng_android.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 21,
            slug: "echo_test".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport {
                platform: "android".into(),
                posture: "fold_cover".into(),
                width_units: 4,
                compact: true,
            },
        }]);
        eng_android.wait_idle(Duration::from_secs(5)).unwrap();
        let and_events = eng_android.drain_events();
        let and_snap = and_events
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("android snapshot missing");
        let has_fallback = and_snap.bricks.iter().any(|b| match b {
            CustomPanelBrick::Custom(n) => {
                matches!(&n.kind, CustomNodeKind::Badge { label, .. } if label == "desktop-only")
            }
            _ => false,
        });
        assert!(has_fallback, "Android mode must expose exec.available === false");
        eng_android.shutdown();
    }

    #[test]
    fn exec_large_bidirectional_stdin_never_deadlocks_and_sandbox_hides_host_and_disable_reenable_remounts() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = superapp_storage::ensure_unified_db(dir.path()).unwrap();
        let db = CustomPanelsDb::open(&db_path).unwrap();

        // 1) Verify globalThis.__superapp_host is hidden AND large 200 KiB stdin through `cat` never deadlocks!
        let code = r#"
import { exec, checking } from "superapp";
import { View, metric } from "superapp/ui";
export default class PipeAndSandbox extends View {
  init(_props, cx) {
    this.hostType = typeof globalThis.__superapp_host;
    this.catLen = "pending";
    this.errCode = "none";
    if (!checking()) {
      cx.spawn(async (cx) => {
        try {
          const big = "x".repeat(200_000);
          const res = await exec("cat", [], { stdin: big, timeoutMs: 3000 });
          this.catLen = String(res.stdout.length);
        } catch (e) {
          this.errCode = e && e.code ? String(e.code) : String(e);
        }
        cx.notify();
      });
    }
  }
  render() {
    return [
      metric({ label: "Host", value: this.hostType }),
      metric({ label: "CatLen", value: this.catLen }),
      metric({ label: "ErrCode", value: this.errCode }),
    ];
  }
}
"#;
        db.create_panel(CreateCustomPanelInput {
            slug: "pipe-sandbox".into(),
            title: "Pipe Sandbox".into(),
            subtitle: String::new(),
            description: String::new(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: vec![CustomPanelCapability::Exec],
            code_js: code.into(),
            note: "v1".into(),
        })
        .unwrap();

        // Desktop: 200 KiB stdin through cat succeeds without deadlock; __superapp_host === "undefined"
        let eng = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), true),
            || {},
        )
        .unwrap();
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();
        eng.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 30,
            slug: "pipe-sandbox".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs = eng.drain_events();
        let snap = evs
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("pipe-sandbox snapshot");
        let get_metric = |s: &superapp_core::CustomPanelSnapshot, lbl: &str| {
            s.bricks.iter().find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match &n.kind {
                    CustomNodeKind::Metric { label, value, .. } if label == lbl => Some(value.clone()),
                    _ => None,
                },
                _ => None,
            })
        };
        assert_eq!(get_metric(&snap, "Host").as_deref(), Some("undefined"));
        assert_eq!(get_metric(&snap, "CatLen").as_deref(), Some("200000"));

        // Disable then re-enable MUST cleanly re-mount the already-open panel!
        eng.dispatch_effect(
            None,
            Effect::CustomPanelSetEnabled {
                slug: "pipe-sandbox".into(),
                enabled: false,
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();
        eng.dispatch_effect(
            None,
            Effect::CustomPanelSetEnabled {
                slug: "pipe-sandbox".into(),
                enabled: true,
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs_re = eng.drain_events();
        let snap_re = evs_re
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("re-enabled open panel must immediately re-mount and publish snapshot");
        assert_eq!(get_metric(&snap_re, "Host").as_deref(), Some("undefined"));
        eng.shutdown();

        // Android mode: exec() rejection MUST carry err.code === "platform_unsupported"!
        let eng_and = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), false),
            || {},
        )
        .unwrap();
        eng_and.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng_and.drain_events();
        eng_and.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 31,
            slug: "pipe-sandbox".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng_and.wait_idle(Duration::from_secs(5)).unwrap();
        let evs_and = eng_and.drain_events();
        let snap_and = evs_and
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("android snapshot");
        assert_eq!(
            get_metric(&snap_and, "ErrCode").as_deref(),
            Some("platform_unsupported"),
            "Android exec rejection must expose err.code === 'platform_unsupported'"
        );
        eng_and.shutdown();
    }

    #[test]
    fn rapid_queued_events_beyond_two_renders_and_grandchild_stdout_drain_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = superapp_storage::ensure_unified_db(dir.path()).unwrap();
        let db = CustomPanelsDb::open(&db_path).unwrap();
        let code = r#"
import { exec } from "superapp";
import { View, header, metric, input } from "superapp/ui";
export default class BurstAndGrandchild extends View {
  init(props, cx) {
    this.text = "";
    this.seen = [];
    this.grandOut = "pending";
    if (exec.available) {
      cx.spawn(async (c) => {
        const res = await exec("sh", ["-c", "echo hi; sleep 30 &"], { timeoutMs: 3000 });
        this.grandOut = res.stdout.trim();
        c.notify();
      });
    }
  }
  render() {
    return [
      header("Burst Test"),
      metric({ label: "Text", value: this.text }),
      metric({ label: "Seen", value: this.seen.join(",") }),
      metric({ label: "Grand", value: this.grandOut }),
      input({ id: "q", value: this.text, onChange: (cx, ev) => { this.text = ev.value; this.seen.push(ev.value); cx.notify(); } }),
    ];
  }
}
"#;
        db.create_panel(CreateCustomPanelInput {
            slug: "burst-grand".into(),
            title: "Burst".into(),
            subtitle: String::new(),
            description: String::new(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: vec![CustomPanelCapability::Exec],
            code_js: code.into(),
            note: "v1".into(),
        })
        .unwrap();

        let eng = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), true),
            || {},
        )
        .unwrap();
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();
        let start = std::time::Instant::now();
        eng.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 40,
            slug: "burst-grand".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "background grandchild `sleep 30 &` must be reaped immediately without hanging"
        );
        let evs = eng.drain_events();
        let snap0 = evs
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("initial snapshot");

        let get_metric = |s: &superapp_core::CustomPanelSnapshot, lbl: &str| {
            s.bricks.iter().find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match &n.kind {
                    CustomNodeKind::Metric { label, value, .. } if label == lbl => Some(value.clone()),
                    _ => None,
                },
                _ => None,
            })
        };
        assert_eq!(
            get_metric(&snap0, "Grand").as_deref(),
            Some("hi"),
            "stdout written before background grandchild must be preserved cleanly"
        );

        let cb1 = snap0
            .bricks
            .iter()
            .find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match &n.kind {
                    CustomNodeKind::Input { on_change, .. } => *on_change,
                    _ => None,
                },
                _ => None,
            })
            .expect("input onChange callback");

        // Fire FOUR rapid queued events ALL referencing the SAME initial displayed callback `cb1`
        // (each causing a JS re-render that creates a newer callback ID)!
        for val in ["a", "ab", "abc", "abcd"] {
            eng.dispatch_effect(
                None,
                Effect::CustomPanelEvent {
                    panel_id: 40,
                    slug: "burst-grand".into(),
                    generation: snap0.generation,
                    callback_id: cb1,
                    payload_json: format!(r#"{{"input_id":"q","value":"{val}"}}"#),
                },
            );
        }
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs2 = eng.drain_events();
        let final_snap = evs2
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("final snapshot after 4 queued events");
        assert_eq!(
            get_metric(&final_snap, "Text").as_deref(),
            Some("abcd"),
            "all 4 rapid queued events against the same displayed callback ID must be accepted"
        );
        assert_eq!(
            get_metric(&final_snap, "Seen").as_deref(),
            Some("a,ab,abc,abcd"),
            "every queued event must execute in FIFO order without dropping the 3rd or 4th"
        );
        eng.shutdown();
    }

    #[test]
    fn heavy_repeating_timers_coalesce_and_shutdown_completes_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = superapp_storage::ensure_unified_db(dir.path()).unwrap();
        let db = CustomPanelsDb::open(&db_path).unwrap();
        // 8 max-allowed 500ms repeating timers, each busy-spinning 200ms per callback!
        let code = r#"
import { View, header, metric } from "superapp/ui";
export default class HeavyTimers extends View {
  init(props, cx) {
    this.ticks = 0;
    for (let i = 0; i < 8; i++) {
      cx.timer.every(500, (c) => {
        const end = Date.now() + 200;
        while (Date.now() < end) {}
        this.ticks += 1;
        c.notify();
      });
    }
  }
  render() {
    return [header("Heavy Timers"), metric({ label: "Ticks", value: String(this.ticks) })];
  }
}
"#;
        db.create_panel(CreateCustomPanelInput {
            slug: "heavy-timers".into(),
            title: "Heavy Timers".into(),
            subtitle: String::new(),
            description: String::new(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: CustomPanelCapability::DEFAULT_SET.to_vec(),
            code_js: code.into(),
            note: "v1".into(),
        })
        .unwrap();

        let eng = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), false),
            || {},
        )
        .unwrap();
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        eng.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 50,
            slug: "heavy-timers".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();

        // Let the 8 heavy repeating timers fire and saturate the worker thread.
        std::thread::sleep(Duration::from_millis(850));

        // Out-of-band shutdown flag MUST interrupt the active JS turn and exit immediately
        // instead of draining queued timer ticks!
        let t0 = std::time::Instant::now();
        eng.shutdown();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(400),
            "shutdown() must interrupt active JS and ignore timer backlog (took {elapsed:?})"
        );
    }

    #[test]
    fn large_512_callback_panel_retains_queued_input_and_button_callbacks_across_rerenders() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = superapp_storage::ensure_unified_db(dir.path()).unwrap();
        let db = CustomPanelsDb::open(&db_path).unwrap();
        // Exact Codex R4 repro: valid 513+ node scroll containing 1 input + 511 buttons (512 callbacks!)
        let code = r#"
import { View, header, metric, scroll, input, button } from "superapp/ui";
export default class LargeCallbacks extends View {
  init() {
    this.text = "";
    this.clicks = 0;
  }
  render() {
    const kids = [
      input({ id: "q", value: this.text, onChange: (cx, ev) => { this.text = ev.value; cx.notify(); } }),
    ];
    for (let i = 0; i < 511; i++) {
      kids.push(button("B" + i, { onClick: (cx) => { this.clicks += 1; cx.notify(); } }));
    }
    return [
      header("Large"),
      metric({ label: "Text", value: this.text }),
      metric({ label: "Clicks", value: String(this.clicks) }),
      scroll(kids, { maxHeightPx: 300 }),
    ];
  }
}
"#;
        db.create_panel(CreateCustomPanelInput {
            slug: "large-cbs".into(),
            title: "Large".into(),
            subtitle: String::new(),
            description: String::new(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: CustomPanelCapability::DEFAULT_SET.to_vec(),
            code_js: code.into(),
            note: "v1".into(),
        })
        .unwrap();

        let eng = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), false),
            || {},
        )
        .unwrap();
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();
        eng.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 60,
            slug: "large-cbs".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs = eng.drain_events();
        let snap0 = evs
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("large-cbs snapshot");

        let scroll_node = snap0
            .bricks
            .iter()
            .find_map(|b| match b {
                CustomPanelBrick::Custom(n)
                    if matches!(n.kind, CustomNodeKind::Scroll { .. }) =>
                {
                    Some(n)
                }
                _ => None,
            })
            .expect("scroll node");
        assert_eq!(scroll_node.children.len(), 512);
        let input_cb = match &scroll_node.children[0].kind {
            CustomNodeKind::Input { on_change, .. } => on_change.expect("input cb"),
            other => panic!("expected input, got {other:?}"),
        };
        let btn0_cb = match &scroll_node.children[1].kind {
            CustomNodeKind::Button { on_click, .. } => *on_click,
            other => panic!("expected button 0, got {other:?}"),
        };
        let btn1_cb = match &scroll_node.children[2].kind {
            CustomNodeKind::Button { on_click, .. } => *on_click,
            other => panic!("expected button 1, got {other:?}"),
        };

        // Queue 3 rapid input edits on `input_cb` PLUS 3 clicks on `btn0_cb` + 1 on `btn1_cb`
        // ALL using the original displayed R0 callback IDs!
        for val in ["a", "ab", "abc"] {
            eng.dispatch_effect(
                None,
                Effect::CustomPanelEvent {
                    panel_id: 60,
                    slug: "large-cbs".into(),
                    generation: snap0.generation,
                    callback_id: input_cb,
                    payload_json: format!(r#"{{"input_id":"q","value":"{val}"}}"#),
                },
            );
        }
        for cb in [btn0_cb, btn0_cb, btn0_cb, btn1_cb] {
            eng.dispatch_effect(
                None,
                Effect::CustomPanelEvent {
                    panel_id: 60,
                    slug: "large-cbs".into(),
                    generation: snap0.generation,
                    callback_id: cb,
                    payload_json: "{}".into(),
                },
            );
        }
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs2 = eng.drain_events();
        let final_snap = evs2
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("final large-cbs snapshot");

        let get_metric = |s: &superapp_core::CustomPanelSnapshot, lbl: &str| {
            s.bricks.iter().find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match &n.kind {
                    CustomNodeKind::Metric { label, value, .. } if label == lbl => Some(value.clone()),
                    _ => None,
                },
                _ => None,
            })
        };
        assert_eq!(
            get_metric(&final_snap, "Text").as_deref(),
            Some("abc"),
            "all 3 queued input edits on 512-callback panel must succeed"
        );
        assert_eq!(
            get_metric(&final_snap, "Clicks").as_deref(),
            Some("4"),
            "all 4 queued button clicks on 512-callback panel must succeed"
        );
        eng.shutdown();
    }

    #[test]
    fn transient_panel_runs_in_memory_without_persisting_to_sqlite_and_supports_flat_flex_styles() {
        let dir = tempfile::tempdir().unwrap();
        let eng = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), false),
            || {},
        )
        .unwrap();
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();

        let v1_code = r#"
import { View, header, row, metric, card, text, button } from "superapp/ui";
import { kv } from "superapp";
export default class TempDashboard extends View {
  init() {
    this.n = kv.get("n") || 0;
  }
  render() {
    return [
      header("Temp Dashboard"),
      row([
        metric({ label: "Older than 30d", value: String(this.n), tone: "alert", flex: 2 }),
        card([
          row([
            text("andrey.rudenko@stelaxis.com", { truncate: true }),
            text("47 / 57", { mono: true }),
          ], { justify: "between", gap: 8 }),
        ], { flexWeight: 3 }),
      ], { gap: 8 }),
      button("Inc", { onClick: (cx) => { this.n += 1; kv.set("n", this.n); cx.notify(); } }),
    ];
  }
}
"#;
        eng.register_transient(superapp_core::TransientCustomPanelSpec {
            slug: "temp-dash".into(),
            title: "Temp Dashboard".into(),
            kind_label: "Transient".into(),
            default_width: 7,
            capabilities: CustomPanelCapability::DEFAULT_SET.to_vec(),
            code_js: v1_code.into(),
        });
        eng.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 77,
            slug: "temp-dash".into(),
            transient: true,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();

        let evs = eng.drain_events();
        let snap1 = evs
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("transient snapshot missing");

        // Verify flat `flex: 2` on `metric()` and `flexWeight: 3` on `card()` decoded properly!
        let row_node = snap1
            .bricks
            .iter()
            .find_map(|b| match b {
                CustomPanelBrick::Custom(n) if matches!(n.kind, CustomNodeKind::Row) => Some(n),
                _ => None,
            })
            .expect("row node missing");
        assert_eq!(row_node.children[0].style.flex_weight, Some(2));
        assert_eq!(row_node.children[1].style.flex_weight, Some(3));

        // Click button -> updates in-memory KV, NEVER touches SQLite `custom_panels` or `custom_panel_kv`!
        let btn_cb = snap1
            .bricks
            .iter()
            .find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match n.kind {
                    CustomNodeKind::Button { on_click, .. } => Some(on_click),
                    _ => None,
                },
                _ => None,
            })
            .expect("Inc button callback missing");
        eng.dispatch_effect(
            None,
            Effect::CustomPanelEvent {
                panel_id: 77,
                slug: "temp-dash".into(),
                generation: snap1.generation,
                callback_id: btn_cb,
                payload_json: "{}".into(),
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();

        // Reload transient panel -> in-memory session KV persists across reload while SQLite stays 100% empty!
        eng.dispatch_effect(
            None,
            Effect::CustomPanelReload {
                slug: "temp-dash".into(),
                transient: true,
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs2 = eng.drain_events();
        let snap2 = evs2
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("reloaded transient snapshot missing");
        let metric_val = snap2.bricks.iter().find_map(|b| match b {
            CustomPanelBrick::Custom(n) if matches!(n.kind, CustomNodeKind::Row) => {
                match &n.children[0].kind {
                    CustomNodeKind::Metric { value, .. } => Some(value.clone()),
                    _ => None,
                }
            }
            _ => None,
        });
        assert_eq!(metric_val.as_deref(), Some("1"));

        let db = CustomPanelsDb::open(eng.db_path()).unwrap();
        assert!(
            db.list_summaries().unwrap().is_empty(),
            "transient panel MUST NEVER be written to custom_panels in superapp.db"
        );
        assert!(
            db.kv_keys("temp-dash").unwrap().is_empty(),
            "transient panel KV MUST NEVER be written to custom_panel_kv in superapp.db"
        );
        eng.shutdown();
    }

    #[test]
    fn reactive_sql_live_use_and_watch_react_to_db_changes_and_suppress_noop_writes() {
        let dir = TempDir::new().unwrap();
        let eng = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), true),
            || {},
        )
        .unwrap();
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();

        // Seed two tables (`items` watched by panel, `other` unwatched).
        {
            let conn = superapp_storage::open_rw(eng.db_path()).unwrap();
            conn.execute_batch(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT NOT NULL, active INTEGER NOT NULL);
                 CREATE TABLE other (id INTEGER PRIMARY KEY, note TEXT NOT NULL);
                 INSERT INTO items VALUES (1, 'alpha', 1);
                 INSERT INTO other VALUES (1, 'unrelated');",
            )
            .unwrap();
        }

        let db = CustomPanelsDb::open(eng.db_path()).unwrap();
        db.create_panel(CreateCustomPanelInput {
            slug: "reactive-test".into(),
            title: "Reactive".into(),
            subtitle: "".into(),
            description: "".into(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: vec![CustomPanelCapability::SqlRead, CustomPanelCapability::Kv],
            code_js: r#"
import { View, header, metric, button } from "superapp/ui";

export default class ReactivePanel extends View {
  init(_props, cx) {
    this.watchFires = 0;
    this.lastDelta = "none";
    this.mode = "active";
    this.liveCount = cx.sql.live(
      "SELECT COUNT(*) AS n FROM items WHERE active = 1",
      [],
      { debounceMs: 50 }
    );
    cx.sql.watch(
      "SELECT COUNT(*) AS n FROM items WHERE active = 1",
      (cx, next, prev) => {
        this.watchFires += 1;
        this.lastDelta = `${prev ? prev.rows[0].n : "init"}->${next.rows[0].n}`;
        cx.notify();
      },
      { debounceMs: 50, fireImmediately: true }
    );
  }
  render(cx) {
    const activeVal = this.mode === "active" ? 1 : 0;
    const listRes = cx.sql.use(
      "SELECT label FROM items WHERE active = ? ORDER BY id ASC",
      [activeVal],
      { debounceMs: 50 }
    );
    const labels = listRes.rows.map((r) => String(r.label)).join(",");
    return [
      header("Reactive"),
      metric({ label: "LiveCount", value: String(this.liveCount.rows[0]?.n ?? 0) }),
      metric({ label: "UseLabels", value: labels }),
      metric({ label: "Watch", value: `${this.watchFires}:${this.lastDelta}` }),
      button("ToggleMode", {
        onClick: (cx) => {
          this.mode = this.mode === "active" ? "inactive" : "active";
          cx.notify();
        },
      }),
    ];
  }
}
"#
            .into(),
            note: "v1".into(),
        })
        .unwrap();

        eng.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 41,
            slug: "reactive-test".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();

        let metric_by_label = |snap: &superapp_core::CustomPanelSnapshot, wanted: &str| {
            snap.bricks.iter().find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match &n.kind {
                    CustomNodeKind::Metric { label, value, .. } if label == wanted => {
                        Some(value.clone())
                    }
                    _ => None,
                },
                _ => None,
            })
        };

        let evs1 = eng.drain_events();
        let snap1 = evs1
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("initial snapshot missing");
        assert_eq!(metric_by_label(&snap1, "LiveCount").as_deref(), Some("1"));
        assert_eq!(metric_by_label(&snap1, "UseLabels").as_deref(), Some("alpha"));
        assert_eq!(metric_by_label(&snap1, "Watch").as_deref(), Some("1:init->1"));
        assert!(!snap1.sql_queries.is_empty(), "active reactive queries should populate context");

        // 1. Writing to an unrelated table (`other`) produces ZERO snapshots!
        {
            let conn = superapp_storage::open_rw(eng.db_path()).unwrap();
            conn.execute("INSERT INTO other VALUES (2, 'still-unrelated')", [])
                .unwrap();
        }
        eng.notify_table_slice_changed(&["other"]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        assert!(
            eng.drain_events().is_empty(),
            "unrelated table change must NOT re-render or fire watch callbacks"
        );

        // 2. Writing an inactive row to `items` does NOT change `WHERE active = 1` output hash -> ZERO snapshots!
        {
            let conn = superapp_storage::open_rw(eng.db_path()).unwrap();
            conn.execute("INSERT INTO items VALUES (2, 'hidden', 0)", [])
                .unwrap();
        }
        eng.notify_table_slice_changed(&["items"]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        assert!(
            eng.drain_events().is_empty(),
            "identical query result hash must suppress JS notification and re-render"
        );

        // 3. Writing an active row to `items` triggers BOTH live UI re-render AND watch callback!
        {
            let conn = superapp_storage::open_rw(eng.db_path()).unwrap();
            conn.execute("INSERT INTO items VALUES (3, 'beta', 1)", [])
                .unwrap();
        }
        eng.notify_table_slice_changed(&["items"]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs3 = eng.drain_events();
        let snap3 = evs3
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("reactive update snapshot missing");
        assert_eq!(metric_by_label(&snap3, "LiveCount").as_deref(), Some("2"));
        assert_eq!(metric_by_label(&snap3, "UseLabels").as_deref(), Some("alpha,beta"));
        assert_eq!(metric_by_label(&snap3, "Watch").as_deref(), Some("2:1->2"));

        // 4. Switching `cx.sql.use` params via button switches to inactive rows cleanly!
        let toggle_cb = snap3
            .bricks
            .iter()
            .find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match n.kind {
                    CustomNodeKind::Button { on_click, .. } => Some(on_click),
                    _ => None,
                },
                _ => None,
            })
            .expect("toggle button missing");
        eng.dispatch_effect(
            None,
            Effect::CustomPanelEvent {
                panel_id: 41,
                slug: "reactive-test".into(),
                generation: snap3.generation,
                callback_id: toggle_cb,
                payload_json: "{}".into(),
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs4 = eng.drain_events();
        let snap4 = evs4
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("switched mode snapshot missing");
        assert_eq!(metric_by_label(&snap4, "UseLabels").as_deref(), Some("hidden"));

        eng.shutdown();
    }

    #[test]
    fn panel_ai_enforces_capabilities_gesture_provenance_render_guard_and_unmount_cancel() {
        use superapp_core::{
            CustomPanelAiFormat, CustomPanelAiOutcome, CustomPanelAiToolMode, CustomPanelAiUsage,
        };

        let dir = TempDir::new().unwrap();
        let eng = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), true),
            || {},
        )
        .unwrap();
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();

        // Seed `items` so a reactive watch callback can trigger a non-gesture AI call.
        {
            let conn = superapp_storage::open_rw(eng.db_path()).unwrap();
            conn.execute_batch(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, val TEXT NOT NULL);
                 INSERT INTO items VALUES (1, 'v1');",
            )
            .unwrap();
        }

        let db = CustomPanelsDb::open(eng.db_path()).unwrap();
        // Panel with `ai` only (NOT `ai_actions`): can call `tools: "read"`/`"none"`, denied `"full"`!
        db.create_panel(CreateCustomPanelInput {
            slug: "ai-reader".into(),
            title: "AI Reader".into(),
            subtitle: "".into(),
            description: "".into(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: vec![CustomPanelCapability::SqlRead, CustomPanelCapability::Ai],
            code_js: r#"
import { View, header, metric, button } from "superapp/ui";
import { ai } from "superapp";

export default class AiReader extends View {
  init(_props, cx) {
    this.status = "idle";
    this.fullErr = "";
    this.renderErr = "";
    cx.sql.watch(
      "SELECT val FROM items WHERE id = 1",
      (cx, next) => {
        cx.spawn(async (cx) => {
          const r = await ai.ask("Auto summarize " + next.rows[0].val, { model: "haiku", tools: "read" });
          this.status = "auto:" + r.text;
          cx.notify();
        });
      },
      { debounceMs: 50 }
    );
  }
  render(_cx) {
    if (!this.renderErr) {
      try {
        ai.ask("illegal in render").catch((e) => { this.renderErr = e.code || e.message; });
      } catch (e) {
        this.renderErr = e.code || e.message;
      }
    }
    return [
      header("AI Reader"),
      metric({ label: "Status", value: this.status }),
      metric({ label: "FullErr", value: this.fullErr }),
      metric({ label: "RenderErr", value: this.renderErr }),
      button("AskJson", {
        onClick: (cx) => {
          cx.spawn(async (cx) => {
            try {
              await ai.ask("try full", { tools: "full" });
            } catch (e) {
              this.fullErr = e.code || e.message;
            }
            const res = await ai.ask("Summarize superapp://panel/mail.inbox", {
              model: "haiku",
              format: {
                type: "json",
                schema: { type: "object", properties: { ok: { type: "boolean" } }, required: ["ok"] },
              },
            });
            this.status = "json:" + String(res.data && res.data.ok) + ":" + res.runLink;
            cx.notify();
          });
        },
      }),
    ];
  }
}
"#
            .into(),
            note: "v1".into(),
        })
        .unwrap();

        eng.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 51,
            slug: "ai-reader".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();

        let metric_by_label = |snap: &superapp_core::CustomPanelSnapshot, wanted: &str| {
            snap.bricks.iter().find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match &n.kind {
                    CustomNodeKind::Metric { label, value, .. } if label == wanted => {
                        Some(value.clone())
                    }
                    _ => None,
                },
                _ => None,
            })
        };

        let evs1 = eng.drain_events();
        let snap1 = evs1
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("initial AI snapshot missing");
        let ask_btn = snap1
            .bricks
            .iter()
            .find_map(|b| match b {
                CustomPanelBrick::Custom(n) => match n.kind {
                    CustomNodeKind::Button { on_click, .. } => Some(on_click),
                    _ => None,
                },
                _ => None,
            })
            .expect("ask button missing");

        // 1. User-gesture button click -> `tools: "full"` rejected (`capability_denied`), valid JSON
        //    request emitted with `from_user_gesture == true` and resolved model `claude-haiku-5-5`!
        eng.dispatch_effect(
            None,
            Effect::CustomPanelEvent {
                panel_id: 51,
                slug: "ai-reader".into(),
                generation: snap1.generation,
                callback_id: ask_btn,
                payload_json: "{}".into(),
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs2 = eng.drain_events();
        let (req_id, from_gesture, req) = evs2
            .iter()
            .find_map(|e| match e {
                CustomPanelEvent::RunAi {
                    request_id,
                    from_user_gesture,
                    request,
                    ..
                } => Some((*request_id, *from_user_gesture, request.clone())),
                _ => None,
            })
            .expect("expected RunAi event on button click");
        assert!(from_gesture, "button click AI call must carry from_user_gesture = true");
        assert_eq!(req.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(req.tools, CustomPanelAiToolMode::ReadOnly);
        assert!(matches!(req.format, CustomPanelAiFormat::Json { .. }));

        // Resolve the AI call -> JS receives parsed `res.data` and updates UI!
        eng.resolve_ai_request(
            req_id,
            CustomPanelAiOutcome {
                ok: true,
                error_code: None,
                error_message: None,
                text: r#"{"ok":true}"#.into(),
                data_json: Some(r#"{"ok":true}"#.into()),
                model: "claude-haiku-5-5".into(),
                chat_id: "chat-9".into(),
                run_id: "run-9".into(),
                run_link: "superapp://panel/agent.session/chat:chat-9".into(),
                tool_calls: 1,
                usage: CustomPanelAiUsage::default(),
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs3 = eng.drain_events();
        let snap3 = evs3
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("post-AI snapshot missing");
        assert_eq!(
            metric_by_label(&snap3, "Status").as_deref(),
            Some("json:true:superapp://panel/agent.session/chat:chat-9")
        );
        assert_eq!(metric_by_label(&snap3, "FullErr").as_deref(), Some("capability_denied"));
        assert_eq!(metric_by_label(&snap3, "RenderErr").as_deref(), Some("invalid_phase"));

        // 2. Reactive SQL callback triggers AI call with `from_user_gesture == false`!
        {
            let conn = superapp_storage::open_rw(eng.db_path()).unwrap();
            conn.execute("UPDATE items SET val = 'v2' WHERE id = 1", [])
                .unwrap();
        }
        eng.notify_table_slice_changed(&["items"]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs4 = eng.drain_events();
        let from_gesture_reactive = evs4
            .iter()
            .find_map(|e| match e {
                CustomPanelEvent::RunAi {
                    from_user_gesture, ..
                } => Some(*from_user_gesture),
                _ => None,
            })
            .expect("expected RunAi event from reactive SQL callback");
        assert!(
            !from_gesture_reactive,
            "reactive SQL callback MUST set from_user_gesture = false"
        );

        // 3. Unmounting panel while AI call is still pending immediately emits CancelPanelAi!
        eng.sync_mounts(vec![]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs5 = eng.drain_events();
        assert!(
            evs5.iter().any(|e| matches!(
                e,
                CustomPanelEvent::CancelPanelAi { panel_id: 51, .. }
            )),
            "unmounting panel with in-flight AI call must emit CancelPanelAi"
        );

        eng.shutdown();
    }

    #[test]
    fn reactive_sql_use_16_replacement_data_version_fallback_and_async_gesture_expiry() {
        fn metric_by_label(snap: &superapp_core::CustomPanelSnapshot, label: &str) -> Option<String> {
            fn walk(n: &superapp_core::CustomUiNode, label: &str) -> Option<String> {
                if let CustomNodeKind::Metric {
                    label: l, value, ..
                } = &n.kind
                    && l == label
                {
                    return Some(value.clone());
                }
                for c in &n.children {
                    if let Some(v) = walk(c, label) {
                        return Some(v);
                    }
                }
                None
            }
            for b in &snap.bricks {
                if let CustomPanelBrick::Custom(n) = b
                    && let Some(v) = walk(n, label)
                {
                    return Some(v);
                }
            }
            None
        }
        fn find_btn_cb(snap: &superapp_core::CustomPanelSnapshot, label: &str) -> Option<u64> {
            fn walk(n: &superapp_core::CustomUiNode, label: &str) -> Option<u64> {
                if let CustomNodeKind::Button {
                    label: l, on_click, ..
                } = &n.kind
                    && l == label
                {
                    return Some(*on_click);
                }
                for c in &n.children {
                    if let Some(id) = walk(c, label) {
                        return Some(id);
                    }
                }
                None
            }
            for b in &snap.bricks {
                if let CustomPanelBrick::Custom(n) = b
                    && let Some(id) = walk(n, label)
                {
                    return Some(id);
                }
            }
            None
        }

        let dir = tempfile::tempdir().unwrap();
        let db_path = superapp_storage::ensure_unified_db(dir.path()).unwrap();
        {
            let conn = superapp_storage::open_rw(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE rev_items (id INTEGER PRIMARY KEY, bucket INTEGER, val TEXT);
                 CREATE TABLE rev_other (id INTEGER PRIMARY KEY, note TEXT);
                 INSERT INTO rev_items VALUES (1, 1, 'a0'), (2, 2, 'b0');
                 INSERT INTO rev_other VALUES (1, 'init');",
            )
            .unwrap();
        }

        // Panel creates 16 `cx.sql.use()` subs, then replaces ALL 16 with new params in one render!
        // Also tests that `await actions.call(...)` inside an onClick clears `from_user_gesture`!
        let code = r#"
import { ai, actions } from "superapp";
import { View, header, metric, button } from "superapp/ui";
export default class CapAndGesture extends View {
  init() {
    this.epoch = 1;
    this.shouldThrow = false;
  }
  render(cx) {
    if (this.shouldThrow) {
      cx.sql.use("SELECT val FROM rev_items WHERE id = ?", [999]);
      throw new Error("boom");
    }
    let lastVal = "";
    for (let i = 0; i < 16; i++) {
      const q = cx.sql.use("SELECT val FROM rev_items WHERE bucket = ? AND ? >= 0", [this.epoch, i], { debounceMs: 50 });
      if (i === 15) lastVal = q.rows[0] ? String(q.rows[0].val) : "empty";
    }
    return [
      header("CapTest"),
      metric({ label: "Epoch", value: String(this.epoch) }),
      metric({ label: "Last16", value: lastVal }),
      button("Switch16", {
        onClick: (cx) => {
          this.epoch = 2;
          cx.notify();
        },
      }),
      button("ActionThenAi", {
        onClick: async () => {
          await actions.call("panels.list", {});
          await ai.ask({ prompt: "after action", tools: "read" });
        },
      }),
    ];
  }
}
"#;
        let db = CustomPanelsDb::open(&db_path).unwrap();
        db.create_panel(CreateCustomPanelInput {
            slug: "cap-gesture".into(),
            title: "Cap Gesture".into(),
            subtitle: String::new(),
            description: String::new(),
            kind_label: "Custom".into(),
            default_width: 6,
            launcher_visible: true,
            capabilities: vec![
                CustomPanelCapability::SqlRead,
                CustomPanelCapability::Actions,
                CustomPanelCapability::Ai,
            ],
            code_js: code.into(),
            note: "v1".into(),
        })
        .unwrap();

        let eng = CustomPanelEngine::start(
            CustomPanelConfig::for_test(dir.path().to_path_buf(), false),
            || {},
        )
        .unwrap();
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();

        eng.sync_mounts(vec![CustomPanelMountSpec {
            panel_id: 71,
            slug: "cap-gesture".into(),
            transient: false,
            arg: String::new(),
            viewport: CustomViewport::default(),
        }]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs0 = eng.drain_events();
        let snap0 = evs0
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("initial snapshot");
        assert_eq!(metric_by_label(&snap0, "Last16").as_deref(), Some("a0"));

        // 1. Replace ALL 16 `cx.sql.use()` queries in one render -> ALL 16 replacements stay live!
        let switch_cb = find_btn_cb(&snap0, "Switch16").expect("Switch16 btn");
        eng.dispatch_effect(
            None,
            Effect::CustomPanelEvent {
                panel_id: 71,
                slug: "cap-gesture".into(),
                generation: snap0.generation,
                callback_id: switch_cb,
                payload_json: "{}".into(),
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let evs1 = eng.drain_events();
        let snap1 = evs1
            .iter()
            .rev()
            .find_map(|e| match e {
                CustomPanelEvent::Snapshot(s) => Some(s.clone()),
                _ => None,
            })
            .expect("post-switch snapshot");
        assert_eq!(metric_by_label(&snap1, "Last16").as_deref(), Some("b0"));

        // 2. External commit to `rev_items` WITHOUT notifying `rev_items`, followed immediately
        //    by an unrelated partial notification `TablesChanged(["rev_other"])` BEFORE the 750ms
        //    `DataVersionPoll`! Must NOT swallow the external commit to `rev_items`, AND sub #16
        //    (the replacement!) MUST refresh to `"b1"`!
        {
            let conn = superapp_storage::open_rw(&db_path).unwrap();
            conn.execute("UPDATE rev_items SET val = 'b1' WHERE bucket = 2", [])
                .unwrap();
        }
        eng.notify_table_slice_changed(&["rev_other"]);
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let _ = eng.drain_events();

        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        let mut saw_b1 = false;
        while std::time::Instant::now() < deadline {
            for ev in eng.drain_events() {
                if let CustomPanelEvent::Snapshot(s) = ev
                    && metric_by_label(&s, "Last16").as_deref() == Some("b1")
                {
                    saw_b1 = true;
                }
            }
            if saw_b1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(
            saw_b1,
            "16th replaced cx.sql.use() subscription must remain reactive AND un-notified external commit must NOT be swallowed by partial TablesChanged"
        );

        // 3. Clicking `ActionThenAi` awaits `actions.call` then invokes `ai.ask`:
        //    gesture privilege MUST expire across async continuation (`from_user_gesture == false`)!
        let action_ai_cb = find_btn_cb(&snap1, "ActionThenAi").expect("ActionThenAi btn");
        eng.dispatch_effect(
            None,
            Effect::CustomPanelEvent {
                panel_id: 71,
                slug: "cap-gesture".into(),
                generation: snap1.generation,
                callback_id: action_ai_cb,
                payload_json: "{}".into(),
            },
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        let core_req_id = loop {
            if let Some(id) = eng.drain_events().into_iter().find_map(|e| match e {
                CustomPanelEvent::ExecuteCoreAction { request_id, .. } => Some(request_id),
                _ => None,
            }) {
                break id;
            }
            assert!(std::time::Instant::now() < deadline, "expected ExecuteCoreAction");
            std::thread::sleep(Duration::from_millis(15));
        };
        eng.dispatch_effect(
            None,
            Effect::CustomPanelCoreActionResult {
                request_id: core_req_id,
                ok: true,
                output_json: "{}".into(),
            },
        );
        eng.wait_idle(Duration::from_secs(5)).unwrap();
        let run_ai_gesture = eng
            .drain_events()
            .into_iter()
            .find_map(|e| match e {
                CustomPanelEvent::RunAi {
                    from_user_gesture, ..
                } => Some(from_user_gesture),
                _ => None,
            })
            .expect("expected RunAi after action completion");
        assert!(
            !run_ai_gesture,
            "from_user_gesture MUST NOT survive across async actions.call/fetch/exec continuations"
        );

        eng.shutdown();
    }
}
