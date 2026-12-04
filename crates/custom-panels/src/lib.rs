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
}
