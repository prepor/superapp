//! Layer-2 Multi-Device Sync Convergence & Adversarial Test Suite (`docs/SYNC_SPEC.md` §8).
//!
//! Covers:
//! 1. Two- and three-device convergence (devices + `app_prefs` + LWW ties + live WS wakeup).
//! 2. Pinned keycheck disambiguation: `WrongSyncKey` vs `RelayKeycheckTampered` vs single corrupt batch quarantine.
//! 3. Same-device old-DB restore without false clone rotation + startup catch-up barrier.
//! 4. True clone detection (both hardware `install_fp` mismatch AND runtime `origin_seq` fork with deterministic single-side rotation + outbox re-stamping).
//! 5. `409` PITR rollback continuity recovery (pinned keycheck verify + deduped re-announce + equal-HLC tie-break preservation!).
//! 6. `410 account_retired` permanent pause after Key Rotation `DELETE` (never re-announcing into wiped DO!).
//! 7. Skewed future-clock remote cell -> local edit convergence (global clamp + per-cell causal monotonicity).
//! 8. `MAX_VALID_HLC` `ClockExhausted` -> `Rotate & Rebase Clocks` -> returning peer authenticated baseline verification & convergence!
//! 9. Account switching (`A -> B -> A`) with isolated outbox/deferred/receipts + same-account Disconnect -> re-Join without false rotation!
//! 10. Multi-part atomic groups (>256 KiB compressed) + whole-group local dead-letter on permanent 4xx without wedging FIFO!
//! 11. `507` storage quota pause preserving outbox intact.
//! 12. Single-process advisory lock preventing dual `SyncEngine` instances on the same DB.

use std::sync::{Arc, Mutex};

use chrono::Utc;
use rusqlite::params;
use serde_json::Value;
use superapp_core::{SyncConnectionState, SyncSecretHandle};
use superapp_storage::sync_meta::{
    LwwCell, MAX_VALID_HLC, SyncBatch, SyncOp, SyncTx, compress_batch, hlc_pack,
    load_sync_self, new_uuidv7,
};
use superapp_storage::{StorageError, open_sync_rw};
use superapp_sync::{
    InMemoryRelay, MemorySyncCredentialStore, SyncCredentialStore, SyncEngine, SyncEngineConfig,
    SyncEvent, SyncJoinMode, encrypt_batch_payload,
};

struct TestNode {
    _dir: tempfile::TempDir,
    db_path: std::path::PathBuf,
    creds: Arc<MemorySyncCredentialStore>,
    events: Arc<Mutex<Vec<SyncEvent>>>,
    engine: Option<SyncEngine>,
}

impl TestNode {
    fn new(
        name: &str,
        install_fp: &str,
        relay: &InMemoryRelay,
        enable_bg_ws: bool,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("superapp.db");
        let creds = Arc::new(MemorySyncCredentialStore::new());
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev_clone = Arc::clone(&events);
        let mut cfg = SyncEngineConfig::new(db_path.clone(), name, "test", install_fp);
        cfg.enable_background_ws = enable_bg_ws;
        let engine = SyncEngine::start(
            cfg,
            Arc::clone(&creds) as Arc<dyn SyncCredentialStore>,
            Arc::new(relay.transport()),
            Arc::new(move |ev| {
                ev_clone.lock().unwrap().push(ev);
            }),
        )
        .unwrap();
        Self {
            _dir: dir,
            db_path,
            creds,
            events,
            engine: Some(engine),
        }
    }

    fn engine(&self) -> &SyncEngine {
        self.engine.as_ref().unwrap()
    }

    fn restart(&mut self, name: &str, install_fp: &str, relay: &InMemoryRelay) {
        if let Some(eng) = self.engine.take() {
            eng.shutdown();
        }
        let ev_clone = Arc::clone(&self.events);
        let mut cfg = SyncEngineConfig::new(self.db_path.clone(), name, "test", install_fp);
        cfg.enable_background_ws = false;
        let engine = SyncEngine::start(
            cfg,
            Arc::clone(&self.creds) as Arc<dyn SyncCredentialStore>,
            Arc::new(relay.transport()),
            Arc::new(move |ev| {
                ev_clone.lock().unwrap().push(ev);
            }),
        )
        .unwrap();
        self.engine = Some(engine);
    }

    fn set_pref(&self, key: &str, value_json: &str, now_ms: i64) -> Result<(), StorageError> {
        let conn = open_sync_rw(&self.db_path)?;
        let mut stx = SyncTx::begin(&conn, now_ms)?;
        stx.conn().execute(
            "INSERT INTO app_prefs (key, value_json, updated_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
                value_json = excluded.value_json,
                updated_ms = excluded.updated_ms",
            params![key, value_json, now_ms],
        )?;
        stx.record_set_cols(
            "app_prefs",
            key,
            vec![
                ("value_json", Value::String(value_json.to_string())),
                ("updated_ms", Value::from(now_ms)),
            ],
            None,
        )?;
        stx.commit()?;
        Ok(())
    }

    fn get_pref(&self, key: &str) -> Option<String> {
        let conn = open_sync_rw(&self.db_path).unwrap();
        conn.query_row(
            "SELECT value_json FROM app_prefs WHERE key = ?1",
            params![key],
            |r| r.get::<_, String>(0),
        )
        .ok()
    }

    fn device_id(&self) -> String {
        let conn = open_sync_rw(&self.db_path).unwrap();
        load_sync_self(&conn).unwrap().device_id
    }
}

#[test]
fn two_and_three_device_convergence_and_two_step_preview() {
    let relay = InMemoryRelay::new(Some("relay-gate-secret".into()));
    let a = TestNode::new("MacBook Pro", "hw-mac-1", &relay, false);
    let b = TestNode::new("Galaxy Fold 8", "hw-fold-1", &relay, false);
    let c = TestNode::new("Studio Mac", "hw-studio-1", &relay, false);

    let h_a = a
        .engine()
        .create_account_blocking(
            "https://sync.example.com".into(),
            Some(zeroize::Zeroizing::new("relay-gate-secret".into())),
            None,
        )
        .unwrap();
    assert!(h_a.configured);
    assert_eq!(h_a.state, SyncConnectionState::Synced);

    a.set_pref("agents.default_model", "\"claude-opus-5-5\"", 1_700_000_001_000)
        .unwrap();
    a.engine().sync_now_blocking().unwrap();

    // Step 1: Read-only preview on B MUST NOT write anything to B's DB!
    let token = a.engine().export_pairing_token_blocking().unwrap();
    let preview = b
        .engine()
        .preview_join_blocking(token.clone(), SyncSecretHandle(1))
        .unwrap();
    assert_eq!(preview.account_fingerprint, h_a.account_fingerprint);
    assert_eq!(preview.relay_host, "sync.example.com");
    assert_eq!(preview.paired_devices.len(), 1);
    assert_eq!(preview.paired_devices[0].name, "MacBook Pro");
    assert!(
        b.get_pref("agents.default_model").is_none(),
        "preview MUST be strictly read-only"
    );

    // Step 2: Confirm join on B & C
    b.engine()
        .confirm_join_blocking(token.clone(), SyncJoinMode::UploadLocalChats, None)
        .unwrap();
    c.engine()
        .confirm_join_blocking(token, SyncJoinMode::DownloadOnly, None)
        .unwrap();

    assert_eq!(
        b.get_pref("agents.default_model").as_deref(),
        Some("\"claude-opus-5-5\"")
    );
    assert_eq!(
        c.get_pref("agents.default_model").as_deref(),
        Some("\"claude-opus-5-5\"")
    );

    // Concurrent offline edits on B and C -> all three converge deterministically!
    b.set_pref("agents.default_model", "\"claude-sonnet-4-6\"", 1_700_000_002_000)
        .unwrap();
    c.set_pref("agents.default_model", "\"claude-haiku-4-5\"", 1_700_000_003_000)
        .unwrap();
    b.engine().sync_now_blocking().unwrap();
    c.engine().sync_now_blocking().unwrap();
    a.engine().sync_now_blocking().unwrap();
    b.engine().sync_now_blocking().unwrap();

    assert_eq!(a.get_pref("agents.default_model"), b.get_pref("agents.default_model"));
    assert_eq!(b.get_pref("agents.default_model"), c.get_pref("agents.default_model"));
    assert_eq!(
        a.get_pref("agents.default_model").as_deref(),
        Some("\"claude-haiku-4-5\"")
    );
}

#[test]
fn pinned_keycheck_distinguishes_tamper_vs_single_corrupt_batch_quarantine() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    let b = TestNode::new("Fold", "hw-b", &relay, false);

    a.engine()
        .create_account_blocking("https://sync.example.com".into(), None, None)
        .unwrap();
    let token = a.engine().export_pairing_token_blocking().unwrap();
    let account_id = {
        let conn = open_sync_rw(&a.db_path).unwrap();
        load_sync_self(&conn).unwrap().account_id
    };
    b.engine()
        .confirm_join_blocking(token, SyncJoinMode::UploadLocalChats, None)
        .unwrap();

    // Push two batches from A: corrupt the FIRST one on the relay while leaving keycheck valid!
    a.set_pref("k1", "\"v1\"", 1_700_000_001_000).unwrap();
    a.engine().sync_now_blocking().unwrap();
    let seq_corrupt = relay.batch_count(&account_id) as i64;
    a.set_pref("k2", "\"v2\"", 1_700_000_002_000).unwrap();
    a.engine().sync_now_blocking().unwrap();

    relay.simulate_corrupt_batch(&account_id, seq_corrupt);

    // B pulls: keycheck still matches pin & decrypts cleanly -> ONLY corrupt batch is quarantined,
    // and subsequent healthy batch `k2` STILL applies!
    let h_b = b.engine().sync_now_blocking().unwrap();
    assert_eq!(h_b.state, SyncConnectionState::Synced);
    assert_eq!(h_b.quarantined_count, 1);
    assert_eq!(b.get_pref("k2").as_deref(), Some("\"v2\""));
    assert!(b.get_pref("k1").is_none());

    // Now tamper with the relay keycheck AND corrupt the next batch -> MUST pause in RelayKeycheckTampered!
    a.set_pref("k3", "\"v3\"", 1_700_000_003_000).unwrap();
    a.engine().sync_now_blocking().unwrap();
    let seq3 = relay.batch_count(&account_id) as i64;
    relay.simulate_corrupt_batch(&account_id, seq3);
    relay.simulate_tamper_keycheck(&account_id, Some(vec![0x01; 64]));

    let h_b2 = b.engine().sync_now_blocking().unwrap();
    assert_eq!(h_b2.state, SyncConnectionState::RelayKeycheckTampered);
}

#[test]
fn same_device_restore_and_pitr_409_equal_hlc_tiebreak_without_false_rotation() {
    let relay = InMemoryRelay::new(None);
    let mut a = TestNode::new("MacBook", "hw-mac", &relay, false);
    let b = TestNode::new("Fold", "hw-fold", &relay, false);

    a.engine()
        .create_account_blocking("https://sync.example.com".into(), None, None)
        .unwrap();
    let orig_a_dev = a.device_id();
    let token = a.engine().export_pairing_token_blocking().unwrap();
    let account_id = {
        let conn = open_sync_rw(&a.db_path).unwrap();
        load_sync_self(&conn).unwrap().account_id
    };
    b.engine()
        .confirm_join_blocking(token, SyncJoinMode::UploadLocalChats, None)
        .unwrap();

    a.set_pref("restore_key", "\"v1\"", 1_700_000_001_000).unwrap();
    a.engine().sync_now_blocking().unwrap();

    // Snapshot A's DB file before writing v2!
    let backup_dir = tempfile::tempdir().unwrap();
    let backup_db = backup_dir.path().join("backup.db");
    {
        let conn = open_sync_rw(&a.db_path).unwrap();
        conn.execute("VACUUM INTO ?1", params![backup_db.to_str().unwrap()])
            .unwrap();
    }

    // Write v2 on A and push to relay.
    a.set_pref("restore_key", "\"v2\"", 1_700_000_002_000).unwrap();
    a.engine().sync_now_blocking().unwrap();

    // Restore old backup onto A (same hardware fp!) and restart engine.
    a.engine.take().unwrap().shutdown();
    let _ = std::fs::remove_file(format!("{}-wal", a.db_path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", a.db_path.display()));
    std::fs::copy(&backup_db, &a.db_path).unwrap();
    a.restart("MacBook", "hw-mac", &relay);
    assert!(a.engine().startup_catchup_required);

    // Syncing restored A MUST recover v2 WITHOUT rotating A's device_id and MUST fire CatchupComplete!
    a.engine().sync_now_blocking().unwrap();
    assert_eq!(a.device_id(), orig_a_dev, "same-device restore MUST NOT rotate device_id");
    assert_eq!(a.get_pref("restore_key").as_deref(), Some("\"v2\""));
    assert!(
        a.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SyncEvent::CatchupComplete { .. })),
        "CatchupComplete must fire once restored catch-up drains"
    );

    // Now test 409 PITR rollback: wipe relay back to seq 1, sync A & B -> neither rotates and data survives!
    relay.simulate_pitr_rollback(&account_id, 1);
    a.engine().sync_now_blocking().unwrap();
    assert_eq!(a.device_id(), orig_a_dev, "409 PITR MUST NOT trigger false clone rotation");
    b.engine().sync_now_blocking().unwrap();
    assert_eq!(b.get_pref("restore_key").as_deref(), Some("\"v2\""));
}

#[test]
fn clone_detection_rotates_on_hardware_mismatch_and_runtime_fork() {
    let relay = InMemoryRelay::new(None);
    let mut src = TestNode::new("Source Mac", "hw-source", &relay, false);
    src.engine()
        .create_account_blocking("https://sync.example.com".into(), None, None)
        .unwrap();
    let orig_dev = src.device_id();
    src.set_pref("k", "\"initial\"", 1_700_000_001_000).unwrap();
    src.engine().sync_now_blocking().unwrap();

    // Case 1: Migration Assistant clone onto NEW hardware (`hw-new-mac`) -> ONLY clone rotates on startup!
    let clone_dir = tempfile::tempdir().unwrap();
    let clone_db = clone_dir.path().join("superapp.db");
    {
        let conn = open_sync_rw(&src.db_path).unwrap();
        conn.execute("VACUUM INTO ?1", params![clone_db.to_str().unwrap()])
            .unwrap();
    }
    // Queue an offline edit inside clone_db BEFORE starting clone engine to test outbox re-stamping!
    {
        let conn = open_sync_rw(&clone_db).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_002_000).unwrap();
        stx.conn()
            .execute(
                "INSERT INTO app_prefs (key, value_json, updated_ms) VALUES ('clone_edit', '\"from-clone\"', 1700000002000)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "app_prefs",
            "clone_edit",
            vec![
                ("value_json", Value::String("\"from-clone\"".into())),
                ("updated_ms", Value::from(1_700_000_002_000i64)),
            ],
            None,
        )
        .unwrap();
        stx.commit().unwrap();
    }

    let clone_creds = Arc::new(MemorySyncCredentialStore::new());
    let tok = src.engine().export_pairing_token_blocking().unwrap();
    let parsed = superapp_sync::PairingToken::parse(&tok).unwrap();
    clone_creds
        .save_bundle_verified(&parsed.master_key, None, &orig_dev)
        .unwrap();

    let mut cfg = SyncEngineConfig::new(clone_db.clone(), "New Mac", "test", "hw-new-mac");
    cfg.enable_background_ws = false;
    let clone_eng = SyncEngine::start(
        cfg,
        clone_creds,
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert_ne!(
        clone_eng.initial_device_id, orig_dev,
        "hardware mismatch clone MUST rotate device_id"
    );
    assert_eq!(src.device_id(), orig_dev, "source Mac MUST keep original device_id");
    clone_eng.sync_now_blocking().unwrap();
    src.engine().sync_now_blocking().unwrap();
    assert_eq!(src.get_pref("clone_edit").as_deref(), Some("\"from-clone\""));
    clone_eng.shutdown();

    // Case 2: Runtime fork with IDENTICAL hardware fingerprint -> deterministic single-side rotation!
    let fork_dir = tempfile::tempdir().unwrap();
    let fork_db = fork_dir.path().join("superapp.db");
    {
        let conn = open_sync_rw(&src.db_path).unwrap();
        conn.execute("VACUUM INTO ?1", params![fork_db.to_str().unwrap()])
            .unwrap();
    }
    let fork_creds = Arc::new(MemorySyncCredentialStore::new());
    fork_creds
        .save_bundle_verified(&parsed.master_key, None, &orig_dev)
        .unwrap();
    let mut fork_cfg = SyncEngineConfig::new(fork_db.clone(), "Fork Mac", "test", "hw-source");
    fork_cfg.enable_background_ws = false;
    let fork_eng = SyncEngine::start(
        fork_cfg,
        fork_creds,
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert_eq!(fork_eng.initial_device_id, orig_dev);

    // Both copies write offline with the SAME `(origin=orig_dev, origin_seq=next)`!
    src.set_pref("fork_a", "\"from-src\"", 1_700_000_005_000).unwrap();
    {
        let conn = open_sync_rw(&fork_db).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_006_000).unwrap();
        stx.conn()
            .execute(
                "INSERT INTO app_prefs (key, value_json, updated_ms) VALUES ('fork_b', '\"from-fork\"', 1700000006000)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "app_prefs",
            "fork_b",
            vec![
                ("value_json", Value::String("\"from-fork\"".into())),
                ("updated_ms", Value::from(1_700_000_006_000i64)),
            ],
            None,
        )
        .unwrap();
        stx.commit().unwrap();
    }

    src.engine().sync_now_blocking().unwrap();
    fork_eng.sync_now_blocking().unwrap();
    src.engine().sync_now_blocking().unwrap();
    fork_eng.sync_now_blocking().unwrap();

    let src_id_after = src.device_id();
    let fork_id_after = {
        let conn = open_sync_rw(&fork_db).unwrap();
        load_sync_self(&conn).unwrap().device_id
    };
    assert_ne!(
        src_id_after, fork_id_after,
        "exactly one side of runtime fork must have rotated to a distinct device_id"
    );
    assert!(
        src_id_after == orig_dev || fork_id_after == orig_dev,
        "deterministic single-side rotation must preserve the other side's device_id"
    );
    assert_eq!(src.get_pref("fork_b").as_deref(), Some("\"from-fork\""));
    let fork_sees_a: String = open_sync_rw(&fork_db)
        .unwrap()
        .query_row("SELECT value_json FROM app_prefs WHERE key = 'fork_a'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fork_sees_a, "\"from-src\"");
    fork_eng.shutdown();
    // Ensure src stays clean on drop
    src.restart("Source Mac", "hw-source", &relay);
}

#[test]
fn rotate_key_retires_old_account_with_410_preventing_resurrection() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    let b = TestNode::new("Fold", "hw-b", &relay, false);

    a.engine()
        .create_account_blocking("https://sync.example.com".into(), None, None)
        .unwrap();
    let old_account_id = {
        let conn = open_sync_rw(&a.db_path).unwrap();
        load_sync_self(&conn).unwrap().account_id
    };
    let old_token = a.engine().export_pairing_token_blocking().unwrap();
    b.engine()
        .confirm_join_blocking(old_token, SyncJoinMode::UploadLocalChats, None)
        .unwrap();

    // Rotate key on A retiring the old DO!
    a.engine().rotate_sync_key_blocking(true).unwrap();
    assert!(relay.is_retired(&old_account_id));

    // Old device B attempts to sync -> MUST hit 410 account_retired, pause cleanly, and NEVER re-announce!
    b.set_pref("stolen_edit", "\"no-resurrect\"", 1_700_000_010_000)
        .unwrap();
    let err = b.engine().sync_now_blocking().unwrap_err();
    assert!(err.contains("account_retired"));
    assert_eq!(
        relay.batch_count(&old_account_id),
        0,
        "retired DO must never accept re-announced history"
    );
}

#[test]
fn skewed_future_clock_and_clock_exhausted_rebase_end_to_end() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    let b = TestNode::new("Fold", "hw-b", &relay, false);

    a.engine()
        .create_account_blocking("https://sync.example.com".into(), None, None)
        .unwrap();
    let token = a.engine().export_pairing_token_blocking().unwrap();
    b.engine()
        .confirm_join_blocking(token, SyncJoinMode::UploadLocalChats, None)
        .unwrap();

    // 1. Skewed future clock (+1 year) on A: B clamps global last_hlc yet B's causal edit STILL beats A!
    let now_ms = Utc::now().timestamp_millis();
    let future_ms = now_ms + 365 * 24 * 3600 * 1000;
    a.set_pref("skew_k", "\"from-future\"", future_ms).unwrap();
    a.engine().sync_now_blocking().unwrap();
    let hb = b.engine().sync_now_blocking().unwrap();
    assert!(hb.clock_skew_notice.is_some());
    assert_eq!(b.get_pref("skew_k").as_deref(), Some("\"from-future\""));

    b.set_pref("skew_k", "\"local-override\"", now_ms).unwrap();
    b.engine().sync_now_blocking().unwrap();
    a.engine().sync_now_blocking().unwrap();
    assert_eq!(a.get_pref("skew_k").as_deref(), Some("\"local-override\""));
    assert_eq!(b.get_pref("skew_k").as_deref(), Some("\"local-override\""));

    // 2. MAX_VALID_HLC clock exhaustion -> local write fails closed with ClockExhausted
    //    -> A runs `Rotate & Rebase Clocks` -> B joins rebased account -> BOTH write cleanly again!
    let account_id = {
        let conn = open_sync_rw(&a.db_path).unwrap();
        load_sync_self(&conn).unwrap().account_id
    };
    let enc_key = {
        let bundle = a.creds.load_bundle().unwrap().unwrap();
        bundle.master_key.derive_keys()
    };
    let peer_dev = b.device_id();
    let max_batch = SyncBatch {
        v: 1,
        batch_id: new_uuidv7(),
        origin: peer_dev.clone(),
        origin_seq: 999,
        created_hlc: MAX_VALID_HLC,
        group_id: None,
        part_index: 0,
        part_count: 1,
        ops: vec![SyncOp::SetCols {
            tbl: "app_prefs".into(),
            row_id: "exhausted_k".into(),
            cells: vec![
                LwwCell {
                    col: "value_json".into(),
                    val: Value::String("\"at-max\"".into()),
                    hlc: MAX_VALID_HLC,
                    writer_origin: None,
                },
                LwwCell {
                    col: "updated_ms".into(),
                    val: Value::from(now_ms),
                    hlc: MAX_VALID_HLC,
                    writer_origin: None,
                },
            ],
        }],
    };
    let (comp, _, _) = compress_batch(&max_batch).unwrap();
    let ct = encrypt_batch_payload(
        &enc_key.enc_key,
        &account_id,
        &max_batch.batch_id,
        &peer_dev,
        &comp,
    )
    .unwrap();
    // Push directly to relay via transport so BOTH A and B observe MAX_VALID_HLC!
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        use superapp_sync::{PushBatchItem, SyncTransport};
        relay
            .transport()
            .push(
                "https://sync.example.com",
                &account_id,
                &enc_key.auth_token,
                None,
                &peer_dev,
                vec![PushBatchItem {
                    batch_id: max_batch.batch_id.clone(),
                    payload: ct,
                }],
            )
            .await
            .unwrap();
    });

    a.engine().sync_now_blocking().unwrap();
    b.engine().sync_now_blocking().unwrap();
    assert_eq!(a.get_pref("exhausted_k").as_deref(), Some("\"at-max\""));
    assert_eq!(b.get_pref("exhausted_k").as_deref(), Some("\"at-max\""));

    // Subsequent edit on exhausted cell MUST fail closed with ClockExhausted!
    let err = a.set_pref("exhausted_k", "\"impossible\"", now_ms).unwrap_err();
    assert!(matches!(err, StorageError::ClockExhausted(_)));

    // Run `Rotate & Rebase Clocks` on A!
    a.engine().rotate_and_rebase_clocks_blocking(true).unwrap();
    let rebased_token = a.engine().export_pairing_token_blocking().unwrap();

    // Preview on B MUST report `clock_rebase == true`!
    let preview = b
        .engine()
        .preview_join_blocking(rebased_token.clone(), SyncSecretHandle(9))
        .unwrap();
    assert!(preview.clock_rebase);

    // B joins rebased account (authenticating baseline commitment via AEAD keycheck!)
    b.engine()
        .confirm_join_blocking(rebased_token, SyncJoinMode::UploadLocalChats, None)
        .unwrap();

    // Now BOTH A and B can edit `exhausted_k` cleanly and converge!
    b.set_pref("exhausted_k", "\"rebased-and-writable\"", now_ms + 5_000)
        .unwrap();
    b.engine().sync_now_blocking().unwrap();
    a.engine().sync_now_blocking().unwrap();
    assert_eq!(
        a.get_pref("exhausted_k").as_deref(),
        Some("\"rebased-and-writable\"")
    );
    assert_eq!(
        b.get_pref("exhausted_k").as_deref(),
        Some("\"rebased-and-writable\"")
    );
}

#[test]
fn account_switch_a_b_a_and_same_account_reconnect_preserve_receipts_and_isolation() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    let peer_b = TestNode::new("AccountB Host", "hw-b", &relay, false);

    a.engine()
        .create_account_blocking("https://sync.example.com".into(), None, None)
        .unwrap();
    let orig_dev = a.device_id();
    let tok_a = a.engine().export_pairing_token_blocking().unwrap();
    a.set_pref("acct_a_pref", "\"hello-a\"", 1_700_000_001_000)
        .unwrap();
    a.engine().sync_now_blocking().unwrap();

    // Queue an offline edit on Account A while relay is offline.
    relay.set_offline(true);
    a.set_pref("acct_a_offline", "\"queued-a\"", 1_700_000_002_000)
        .unwrap();
    relay.set_offline(false);

    // Create Account B on peer_b and switch A -> B (DownloadOnly)!
    peer_b
        .engine()
        .create_account_blocking("https://sync.example.com".into(), None, None)
        .unwrap();
    let tok_b = peer_b.engine().export_pairing_token_blocking().unwrap();
    a.engine()
        .confirm_join_blocking(tok_b, SyncJoinMode::DownloadOnly, None)
        .unwrap();
    peer_b.engine().sync_now_blocking().unwrap();
    assert!(
        peer_b.get_pref("acct_a_offline").is_none(),
        "Account A's queued outbox MUST NOT leak into Account B"
    );

    // Disconnect and re-Join Account A -> must NOT rotate device_id!
    a.engine().disconnect_blocking().unwrap();
    a.engine()
        .confirm_join_blocking(tok_a, SyncJoinMode::UploadLocalChats, None)
        .unwrap();
    assert_eq!(
        a.device_id(),
        orig_dev,
        "Disconnect -> re-Join same account MUST keep receipts and never false-rotate"
    );
}

#[test]
fn multipart_atomic_group_and_whole_group_dead_letter_and_quota_507() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    let b = TestNode::new("Fold", "hw-b", &relay, false);

    a.engine()
        .create_account_blocking("https://sync.example.com".into(), None, None)
        .unwrap();
    let token = a.engine().export_pairing_token_blocking().unwrap();
    b.engine()
        .confirm_join_blocking(token, SyncJoinMode::UploadLocalChats, None)
        .unwrap();

    // Create a multi-part atomic group (> 256 KiB compressed using incompressible pseudo-random ASCII strings!)
    let mut prng: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut make_incompressible = |len: usize| -> String {
        let mut s = String::with_capacity(len);
        const ALPH: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        for _ in 0..len {
            prng ^= prng << 13;
            prng ^= prng >> 7;
            prng ^= prng << 17;
            s.push(ALPH[(prng as usize) & 63] as char);
        }
        s
    };

    {
        let conn = open_sync_rw(&a.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_005_000).unwrap();
        for i in 0..4 {
            let key = format!("blob_{i}");
            let val = format!("\"{}\"", make_incompressible(110_000));
            stx.conn()
                .execute(
                    "INSERT INTO app_prefs (key, value_json, updated_ms) VALUES (?1, ?2, 1700000005000)",
                    params![&key, &val],
                )
                .unwrap();
            stx.record_set_cols(
                "app_prefs",
                &key,
                vec![
                    ("value_json", Value::String(val)),
                    ("updated_ms", Value::from(1_700_000_005_000i64)),
                ],
                None,
            )
            .unwrap();
        }
        let outcome = stx.commit().unwrap();
        assert!(
            outcome.enqueued_batches >= 2,
            "expected multi-part atomic group (got {} parts)",
            outcome.enqueued_batches
        );
    }

    a.engine().sync_now_blocking().unwrap();
    b.engine().sync_now_blocking().unwrap();
    for i in 0..4 {
        assert!(
            b.get_pref(&format!("blob_{i}")).is_some(),
            "all parts of multi-part atomic group must apply on B"
        );
    }

    // Whole-group dead-letter on permanent 4xx: enqueue a 2-part group + subsequent normal edit,
    // inject HTTP 413 for the group, verify whole group moves to sync_local_dead_letter and FIFO unblocks!
    {
        let conn = open_sync_rw(&a.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_006_000).unwrap();
        for i in 0..4 {
            let key = format!("dl_blob_{i}");
            let val = format!("\"{}\"", make_incompressible(110_000));
            stx.conn()
                .execute(
                    "INSERT INTO app_prefs (key, value_json, updated_ms) VALUES (?1, ?2, 1700000006000)",
                    params![&key, &val],
                )
                .unwrap();
            stx.record_set_cols(
                "app_prefs",
                &key,
                vec![
                    ("value_json", Value::String(val)),
                    ("updated_ms", Value::from(1_700_000_006_000i64)),
                ],
                None,
            )
            .unwrap();
        }
        let outcome = stx.commit().unwrap();
        assert!(outcome.enqueued_batches >= 2);
    }
    relay.set_forced_push_error(Some((413, "rejected group".into())));
    let h_dl = a.engine().sync_now_blocking().unwrap();
    assert!(
        h_dl.local_dead_letter_count >= 2,
        "all parts of rejected group must move to sync_local_dead_letter"
    );
    assert_eq!(h_dl.pending_outbox_count, 0, "FIFO outbox must not be wedged");
    relay.set_forced_push_error(None);

    // Subsequent edit succeeds immediately!
    a.set_pref("after_dl", "\"unblocked\"", 1_700_000_007_000)
        .unwrap();
    a.engine().sync_now_blocking().unwrap();
    b.engine().sync_now_blocking().unwrap();
    assert_eq!(b.get_pref("after_dl").as_deref(), Some("\"unblocked\""));

    // 507 Storage quota cap: preserves outbox and surfaces QuotaExceeded!
    let account_id = {
        let conn = open_sync_rw(&a.db_path).unwrap();
        load_sync_self(&conn).unwrap().account_id
    };
    relay.set_quota_bytes(&account_id, 1024);
    a.set_pref("over_quota", "\"still-queued\"", 1_700_000_008_000)
        .unwrap();
    let q_res = a.engine().sync_now_blocking();
    assert!(q_res.is_err());
    let pending: i64 = open_sync_rw(&a.db_path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
        .unwrap();
    assert!(pending >= 1, "507 must preserve outbox rows without dead-lettering");
}

#[test]
fn single_process_advisory_lock_rejects_second_engine_on_same_db() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);

    let mut dup_cfg = SyncEngineConfig::new(a.db_path.clone(), "Dup", "test", "hw-a");
    dup_cfg.enable_background_ws = false;
    let err = SyncEngine::start(
        dup_cfg,
        Arc::new(MemorySyncCredentialStore::new()),
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    )
    .err();
    assert!(
        err.is_some(),
        "second SyncEngine on the exact same DB path must fail fast"
    );
    let _ = hlc_pack(1, 0);
}

#[test]
fn resumable_rotate_rebase_and_pending_retirement_recovery() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    a.set_pref("k1", "\"initial\"", 1_700_000_001_000).unwrap();
    a.engine().sync_now_blocking().unwrap();

    let old_acct = load_sync_self(&open_sync_rw(&a.db_path).unwrap())
        .unwrap()
        .account_id;

    // Inject transient network failure on baseline push during Rotate & Rebase Clocks +
    // transient network failure on old-account DELETE retirement!
    relay.set_fail_next_push_network(Some("simulated mid-rebase drop".into()));
    relay.set_fail_next_delete(Some("simulated retire drop".into()));

    let rot_err = a.engine().rotate_and_rebase_clocks_blocking(true);
    assert!(
        rot_err.is_err(),
        "rotate & rebase MUST fail cleanly before sealing keycheck if baseline push drops"
    );

    let after_drop = load_sync_self(&open_sync_rw(&a.db_path).unwrap()).unwrap();
    assert_ne!(after_drop.account_id, old_acct);
    assert!(
        after_drop.pending_rebase_finalize,
        "pending_rebase_finalize MUST stay 1 across mid-rebase push failure"
    );
    assert!(
        !relay.has_keycheck(&after_drop.account_id),
        "new DO MUST NOT receive PUT /keycheck before baseline upload completes"
    );

    // Next sync cycle automatically resumes baseline upload, seals PUT /keycheck, AND
    // retries old-account DELETE (which fails once -> keeps pending retirement & surfaces warning!).
    let h_resumed = a.engine().sync_now_blocking().unwrap();
    let after_resume = load_sync_self(&open_sync_rw(&a.db_path).unwrap()).unwrap();
    assert!(!after_resume.pending_rebase_finalize);
    assert!(
        relay.has_keycheck(&after_resume.account_id),
        "resumed cycle MUST seal PUT /keycheck after baseline pushes"
    );
    assert!(
        !relay.is_retired(&old_acct),
        "first DELETE failed transiently, so old account is not retired yet"
    );
    assert!(
        h_resumed
            .status_detail
            .as_deref()
            .is_some_and(|s| s.contains("retirement")),
        "transient retirement failure MUST surface explicit warning instead of silent Synced"
    );

    // Next sync cycle automatically succeeds in retiring the old DO and clears the warning!
    let h_final = a.engine().sync_now_blocking().unwrap();
    assert!(
        relay.is_retired(&old_acct),
        "persisted KEY_SYNC_PENDING_RETIRE MUST retire old DO on retry"
    );
    assert!(h_final.status_detail.is_none());
}

#[test]
fn rebase_join_merges_post_baseline_tail_by_lww_and_imports_buffered_edits() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    let b = TestNode::new("Fold", "hw-b", &relay, false);
    let c = TestNode::new("iPad", "hw-c", &relay, false);

    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    a.set_pref("shared_pref", "\"v0\"", 1_700_000_001_000).unwrap();
    a.engine().sync_now_blocking().unwrap();

    let tok_old = a.engine().export_pairing_token_blocking().unwrap();
    b.engine()
        .confirm_join_blocking(tok_old, SyncJoinMode::UploadLocalChats, Some("Fold".into()))
        .unwrap();

    // B writes an offline unsynced edit on the old account before A rebases.
    b.set_pref("b_offline", "\"keep-me\"", 1_700_000_002_000)
        .unwrap();

    // A executes Rotate & Rebase Clocks -> brand-new account with committed baseline.
    a.engine().rotate_and_rebase_clocks_blocking(true).unwrap();
    let tok_rebased = a.engine().export_pairing_token_blocking().unwrap();

    // C joins the rebased account and pushes a post-baseline HIGH-HLC edit to `shared_pref`.
    c.engine()
        .confirm_join_blocking(
            tok_rebased.clone(),
            SyncJoinMode::UploadLocalChats,
            Some("iPad".into()),
        )
        .unwrap();
    c.set_pref("shared_pref", "\"winner-c-high\"", 1_700_000_090_000)
        .unwrap();
    c.engine().sync_now_blocking().unwrap();

    // A writes a post-baseline LOWER-HLC edit to `shared_pref` and pushes it AFTER C's batch
    // (so A's lower-HLC edit sits at a HIGHER server_seq on the relay!).
    a.set_pref("shared_pref", "\"loser-a-low\"", 1_700_000_010_000)
        .unwrap();
    a.engine().sync_now_blocking().unwrap();

    // Now returning peer B joins the rebased account!
    let h_b = b
        .engine()
        .confirm_join_blocking(
            tok_rebased,
            SyncJoinMode::UploadLocalChats,
            Some("Fold".into()),
        )
        .unwrap();
    assert_eq!(
        b.get_pref("shared_pref").as_deref(),
        Some("\"winner-c-high\""),
        "returning rebase peer MUST merge post-baseline tail by (hlc, origin) LWW, NOT arrival order"
    );
    assert_eq!(
        h_b.rebase_buffer_count, 1,
        "B's unsynced pre-rebase edit MUST be buffered for user review"
    );

    // User approves importing buffered edits -> fresh post-rebase HLCs replicate to A & C!
    let h_imp = b.engine().import_rebase_buffer_blocking().unwrap();
    assert_eq!(h_imp.rebase_buffer_count, 0);
    a.engine().sync_now_blocking().unwrap();
    c.engine().sync_now_blocking().unwrap();
    assert_eq!(a.get_pref("b_offline").as_deref(), Some("\"keep-me\""));
    assert_eq!(c.get_pref("b_offline").as_deref(), Some("\"keep-me\""));
}

#[test]
fn fatal_keycheck_tamper_during_409_pauses_without_uploading_outbox() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    a.set_pref("k1", "\"v1\"", 1_700_000_001_000).unwrap();
    a.engine().sync_now_blocking().unwrap();

    let acct = load_sync_self(&open_sync_rw(&a.db_path).unwrap())
        .unwrap()
        .account_id;
    let before_batches = relay.batch_count(&acct);
    assert!(before_batches >= 1);

    // Queue a local edit offline, then relay suffers a 409 rollback AND tampers/wipes keycheck!
    a.set_pref("secret_pending", "\"must-not-upload\"", 1_700_000_002_000)
        .unwrap();
    relay.simulate_pitr_rollback(&acct, 0);
    relay.simulate_tamper_keycheck(&acct, None);

    let h = a.engine().sync_now_blocking().unwrap();
    assert_eq!(h.state, SyncConnectionState::RelayKeycheckTampered);
    assert_eq!(
        relay.batch_count(&acct),
        0,
        "paused fatal keycheck tamper during 409 MUST NEVER upload pending outbox!"
    );
    assert!(
        h.pending_outbox_count >= 1,
        "outbox rows must remain local while paused"
    );
}

#[test]
fn retry_quarantined_preserves_continuity_cursor_without_spurious_409() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    let b = TestNode::new("Fold", "hw-b", &relay, false);

    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    let tok = a.engine().export_pairing_token_blocking().unwrap();
    b.engine()
        .confirm_join_blocking(tok, SyncJoinMode::UploadLocalChats, Some("Fold".into()))
        .unwrap();

    // Push two distinct batches from A: corrupt the first so B quarantines it, keep the second valid.
    a.set_pref("q1", "\"bad\"", 1_700_000_001_000).unwrap();
    a.engine().sync_now_blocking().unwrap();
    let acct = load_sync_self(&open_sync_rw(&a.db_path).unwrap())
        .unwrap()
        .account_id;
    let corrupt_seq = relay.batch_count(&acct) as i64;
    relay.simulate_corrupt_batch(&acct, corrupt_seq);

    a.set_pref("q2", "\"good\"", 1_700_000_002_000).unwrap();
    a.engine().sync_now_blocking().unwrap();

    let h_b = b.engine().sync_now_blocking().unwrap();
    assert_eq!(h_b.quarantined_count, 1);
    assert_eq!(b.get_pref("q2").as_deref(), Some("\"good\""));

    let before_self = load_sync_self(&open_sync_rw(&b.db_path).unwrap()).unwrap();
    let _ = b.engine().retry_quarantined_blocking().unwrap();
    let after_self = load_sync_self(&open_sync_rw(&b.db_path).unwrap()).unwrap();
    assert_eq!(
        after_self.last_server_batch_id, before_self.last_server_batch_id,
        "Retry Quarantined MUST NOT overwrite continuity cursor last_server_batch_id"
    );
    assert_eq!(after_self.received_server_seq, before_self.received_server_seq);

    // Next pull MUST succeed without triggering a 409 log_gen bump!
    b.engine().sync_now_blocking().unwrap();
    let after_pull = load_sync_self(&open_sync_rw(&b.db_path).unwrap()).unwrap();
    assert_eq!(
        after_pull.log_gen, before_self.log_gen,
        "next pull after Retry Quarantined MUST NOT hit spurious 409"
    );
}

#[test]
fn permanent_4xx_in_packed_push_dead_letters_only_offending_unit() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    let b = TestNode::new("Fold", "hw-b", &relay, false);

    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    let tok = a.engine().export_pairing_token_blocking().unwrap();
    b.engine()
        .confirm_join_blocking(tok, SyncJoinMode::UploadLocalChats, Some("Fold".into()))
        .unwrap();

    // Queue 3 independent outbox batches on A before pushing together in one packed push.
    a.set_pref("u1", "\"good-1\"", 1_700_000_001_000).unwrap();
    a.set_pref("u2", "\"bad-2\"", 1_700_000_002_000).unwrap();
    a.set_pref("u3", "\"good-3\"", 1_700_000_003_000).unwrap();

    let batch_ids: Vec<String> = {
        let conn = open_sync_rw(&a.db_path).unwrap();
        let mut stmt = conn
            .prepare("SELECT batch_id FROM sync_outbox ORDER BY seq ASC")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(batch_ids.len(), 3);
    relay.reject_batch_id_with_4xx(batch_ids[1].clone());

    let h_a = a.engine().sync_now_blocking().unwrap();
    assert_eq!(
        h_a.local_dead_letter_count, 1,
        "ONLY the single offending batch may be dead-lettered"
    );
    assert_eq!(h_a.pending_outbox_count, 0);

    b.engine().sync_now_blocking().unwrap();
    assert_eq!(b.get_pref("u1").as_deref(), Some("\"good-1\""));
    assert_eq!(b.get_pref("u2"), None);
    assert_eq!(b.get_pref("u3").as_deref(), Some("\"good-3\""));
}

#[test]
fn android_key_invalidated_rotates_once_and_persists_new_device_id() {
    let relay = InMemoryRelay::new(None);
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let creds = Arc::new(MemorySyncCredentialStore::new());

    // Initial launch creates account & persists device_id in keystore.
    let mut cfg1 = SyncEngineConfig::new(db_path.clone(), "Fold", "Android", "android-fp");
    cfg1.enable_background_ws = false;
    let eng1 = SyncEngine::start(
        cfg1.clone(),
        Arc::clone(&creds) as Arc<dyn superapp_sync::SyncCredentialStore>,
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    let dev_1 = eng1.initial_device_id.clone();
    eng1.create_account_blocking("https://relay.example".into(), None, Some("Fold".into()))
        .unwrap();
    eng1.shutdown();

    // Simulate Android D2D Keystore invalidation!
    creds.simulate_key_invalidated(Some("d2d_transfer".into()));

    // First launch after KeyInvalidated rotates device_id ONCE and rewrites KEY_SYNC_DEVICE_ID!
    let eng2 = SyncEngine::start(
        cfg1.clone(),
        Arc::clone(&creds) as Arc<dyn superapp_sync::SyncCredentialStore>,
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    let dev_2 = eng2.initial_device_id.clone();
    assert_ne!(dev_2, dev_1, "KeyInvalidated MUST rotate device_id once");
    eng2.shutdown();

    // Second restart MUST NOT rotate device_id again!
    let eng3 = SyncEngine::start(
        cfg1,
        Arc::clone(&creds) as Arc<dyn superapp_sync::SyncCredentialStore>,
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert_eq!(
        eng3.initial_device_id, dev_2,
        "persisted replacement KEY_SYNC_DEVICE_ID MUST prevent rotating again on subsequent launches"
    );
    eng3.shutdown();
}

#[test]
fn two_phase_staged_key_recovery_and_pre_switch_retire_guard_and_fail_closed_device_id() {
    use superapp_sync::{
        PendingRetireAccount, SyncCredentialStore, SyncMasterKey,
    };

    let relay = InMemoryRelay::new(None);
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("superapp.db");
    let creds = Arc::new(MemorySyncCredentialStore::new());

    let mut cfg = SyncEngineConfig::new(db_path.clone(), "Mac", "macOS", "hw-1");
    cfg.enable_background_ws = false;
    let eng = SyncEngine::start(
        cfg.clone(),
        Arc::clone(&creds) as Arc<dyn SyncCredentialStore>,
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    eng.create_account_blocking("https://relay.example".into(), None, Some("Mac".into()))
        .unwrap();
    let old_tok = eng.export_pairing_token_blocking().unwrap();
    let old_parsed = superapp_sync::PairingToken::parse(&old_tok).unwrap();
    let old_keys = old_parsed.master_key.derive_keys();
    let dev_id = eng.initial_device_id.clone();
    eng.shutdown();

    // Case 1: Crash AFTER writing PendingRetireAccount + KEY_SYNC_STAGED_MASTER_KEY, BEFORE
    // SQLite switched away from `old_keys.account_id`!
    let new_mk = SyncMasterKey::generate().unwrap();
    let new_keys = new_mk.derive_keys();
    creds
        .save_pending_retire_verified(&PendingRetireAccount {
            relay_url: "https://relay.example".into(),
            account_id: old_keys.account_id.clone(),
            successor_account_id: new_keys.account_id.clone(),
            auth_token: old_keys.auth_token.to_string(),
            admin_token: old_keys.admin_token.to_string(),
            relay_access_token: None,
        })
        .unwrap();
    creds
        .stage_bundle_verified(&old_keys.account_id, &new_mk, None, &dev_id)
        .unwrap();

    // Restart: MUST stay on live `old_keys.account_id`, clear orphan staged key + stale retire,
    // and NEVER self-retire the live old account!
    let eng_pre = SyncEngine::start(
        cfg.clone(),
        Arc::clone(&creds) as Arc<dyn SyncCredentialStore>,
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    let h_pre = eng_pre.sync_now_blocking().unwrap();
    assert_eq!(h_pre.state, SyncConnectionState::Synced);
    assert!(
        !relay.is_retired(&old_keys.account_id),
        "pre-switch crash MUST NEVER retire the still-live account!"
    );
    assert!(creds.load_pending_retire().is_none());
    assert!(creds.load_staged_bundle().is_none());
    eng_pre.shutdown();

    // Case 2: Crash AFTER SQLite committed `new_keys.account_id`, BEFORE Keychain promoted
    // `KEY_SYNC_STAGED_MASTER_KEY` -> `KEY_SYNC_MASTER_KEY`!
    creds
        .stage_bundle_verified(&old_keys.account_id, &new_mk, None, &dev_id)
        .unwrap();
    {
        let conn = open_sync_rw(&db_path).unwrap();
        conn.execute(
            "UPDATE sync_self SET account_id = ?1, keycheck_sha256 = NULL, received_server_seq = 0, applied_server_seq = 0, last_server_batch_id = '' WHERE id = 1",
            params![&new_keys.account_id],
        )
        .unwrap();
    }
    let eng_post = SyncEngine::start(
        cfg.clone(),
        Arc::clone(&creds) as Arc<dyn SyncCredentialStore>,
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    let h_post = eng_post.sync_now_blocking().unwrap();
    assert_eq!(
        h_post.state,
        SyncConnectionState::Synced,
        "post-SQLite-commit crash MUST auto-promote KEY_SYNC_STAGED_MASTER_KEY without WrongSyncKey"
    );
    let promoted = creds.load_bundle().unwrap().unwrap();
    assert_eq!(
        promoted.master_key.derive_keys().account_id,
        new_keys.account_id
    );
    assert!(creds.load_staged_bundle().is_none());
    eng_post.shutdown();

    // Case 3: Fail-closed KeyInvalidated when keystore write fails + fail-closed DB barrier helper!
    creds.simulate_key_invalidated(Some("d2d".into()));
    creds.simulate_write_failure(Some("keystore locked".into()));
    let fail_res = SyncEngine::start(
        cfg,
        Arc::clone(&creds) as Arc<dyn SyncCredentialStore>,
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    );
    assert!(
        fail_res.is_err(),
        "KeyInvalidated with failing device_id write MUST fail closed before mutating sync_self"
    );
    let cur_dev = load_sync_self(&open_sync_rw(&db_path).unwrap())
        .unwrap()
        .device_id;
    assert_eq!(cur_dev, dev_id);
    assert!(
        superapp_storage::sync_meta::db_has_configured_sync_account(&db_path),
        "host shells MUST still defer startup sweep when SyncEngine::start fails on configured DB"
    );
}

#[test]
fn download_only_on_rebase_join_keeps_private_local_chats_excluded() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-a", &relay, false);
    let b = TestNode::new("Fold", "hw-b", &relay, false);

    // Initialize `agent_chats` + `agent_chat_sync_scope` on both nodes.
    for p in [&a.db_path, &b.db_path] {
        let conn = open_sync_rw(p).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_chats (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                created_ms INTEGER NOT NULL DEFAULT 0,
                updated_ms INTEGER NOT NULL DEFAULT 0,
                deleted_ms INTEGER
             );
             CREATE TABLE IF NOT EXISTS agent_chat_sync_scope (
                chat_id TEXT PRIMARY KEY,
                sync_excluded INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();
    }

    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    {
        let conn = open_sync_rw(&a.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_001_000).unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_chats VALUES ('chat-shared', 'Shared', 'claude', 1, 1, NULL)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "chat-shared",
            vec![
                ("title", Value::String("Shared".into())),
                ("model", Value::String("claude".into())),
                ("created_ms", Value::from(1)),
                ("updated_ms", Value::from(1)),
                ("deleted_ms", Value::Null),
            ],
            Some("chat-shared"),
        )
        .unwrap();
        stx.commit().unwrap();
    }
    a.engine().sync_now_blocking().unwrap();
    a.engine().rotate_and_rebase_clocks_blocking(true).unwrap();
    let tok_rebased = a.engine().export_pairing_token_blocking().unwrap();

    // B has a private local chat BEFORE joining A's rebased account in DownloadOnly mode!
    {
        let conn = open_sync_rw(&b.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_002_000).unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_chats VALUES ('chat-private', 'Private Diary', 'claude', 2, 2, NULL)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "chat-private",
            vec![
                ("title", Value::String("Private Diary".into())),
                ("model", Value::String("claude".into())),
                ("created_ms", Value::from(2)),
                ("updated_ms", Value::from(2)),
                ("deleted_ms", Value::Null),
            ],
            Some("chat-private"),
        )
        .unwrap();
        stx.commit().unwrap();
    }

    let h_b = b
        .engine()
        .confirm_join_blocking(tok_rebased, SyncJoinMode::DownloadOnly, Some("Fold".into()))
        .unwrap();
    assert_eq!(
        h_b.rebase_buffer_count, 0,
        "DownloadOnly private chat must NOT be buffered into rebase upload buffer"
    );

    let conn_b = open_sync_rw(&b.db_path).unwrap();
    let priv_excl: i64 = conn_b
        .query_row(
            "SELECT sync_excluded FROM agent_chat_sync_scope WHERE chat_id = 'chat-private'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(priv_excl, 1, "private local chat MUST remain sync_excluded = 1 on rebase DownloadOnly join");

    let shared_excl: i64 = conn_b
        .query_row(
            "SELECT COALESCE((SELECT sync_excluded FROM agent_chat_sync_scope WHERE chat_id = 'chat-shared'), 0)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(shared_excl, 0, "baseline shared chat MUST be sync-enabled (sync_excluded = 0)");

    // Sync both ways and verify A NEVER receives B's private chat!
    b.engine().sync_now_blocking().unwrap();
    a.engine().sync_now_blocking().unwrap();
    let a_has_priv: i64 = open_sync_rw(&a.db_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agent_chats WHERE id = 'chat-private'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(a_has_priv, 0, "private chat MUST NEVER leak to peers on DownloadOnly rebase join");
}

#[test]
fn staged_bundle_survives_failed_promotion_second_transition_and_partial_token_crash() {
    use superapp_sync::{
        KEY_SYNC_MASTER_KEY, KEY_SYNC_RELAY_TOKEN, KEY_SYNC_STAGED_BUNDLE, PairingToken,
    };

    let relay = InMemoryRelay::new(Some("tok-A".into()));
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("r3_creds.db");
    let creds = Arc::new(MemorySyncCredentialStore::new());
    let cfg = SyncEngineConfig::new(db_path.clone(), "Mac", "macOS", "fp-r3-creds");

    let eng = SyncEngine::start(
        cfg.clone(),
        Arc::clone(&creds) as Arc<dyn SyncCredentialStore>,
        Arc::new(relay.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    eng.create_account_blocking(
        "https://relay.example".into(),
        Some(zeroize::Zeroizing::new("tok-A".into())),
        Some("Mac".into()),
    )
    .unwrap();
    let acct_a = load_sync_self(&open_sync_rw(&db_path).unwrap())
        .unwrap()
        .account_id;

    // R3.1: Fail live `KEY_SYNC_MASTER_KEY` writes during A -> B rotation so SQLite commits B
    // while promotion fails (`live = A`, `staged = B`).
    creds.simulate_write_failure_for_key(
        KEY_SYNC_MASTER_KEY,
        Some("transient keychain write error".into()),
    );
    eng.rotate_sync_key_blocking(false).unwrap();
    let acct_b = load_sync_self(&open_sync_rw(&db_path).unwrap())
        .unwrap()
        .account_id;
    assert_ne!(acct_a, acct_b);

    // Export pairing token MUST return B's key (from staged), NEVER stale live A!
    let exported = eng.export_pairing_token_blocking().unwrap();
    let exported_acct = PairingToken::parse(&exported)
        .unwrap()
        .master_key
        .derive_keys()
        .account_id
        .clone();
    assert_eq!(
        exported_acct, acct_b,
        "export_pairing_token MUST NEVER export stale live A key after failed promotion"
    );

    // Attempting B -> C while promotion of B still fails MUST abort BEFORE overwriting staged B!
    let second_res = eng.rotate_sync_key_blocking(false);
    assert!(
        second_res.is_err(),
        "second transition MUST refuse to overwrite unpromoted committed staged bundle"
    );
    let still_staged = creds
        .load_staged_bundle()
        .expect("staged B bundle MUST remain intact after aborted B->C");
    assert_eq!(
        still_staged.master_key.derive_keys().account_id,
        acct_b,
        "B's ONLY master key MUST NOT be lost"
    );
    eng.shutdown();

    // R3.2: Partial promotion crash — `live.master = B`, `live.relay_token = "tok-A"` (stale!),
    // while `KEY_SYNC_STAGED_BUNDLE` holds the complete `(B, "tok-B")`!
    creds.simulate_write_failure_for_key(KEY_SYNC_MASTER_KEY, None);
    let relay_b = InMemoryRelay::new(Some("tok-B".into()));
    let dev_id = load_sync_self(&open_sync_rw(&db_path).unwrap())
        .unwrap()
        .device_id;
    let mk_b = still_staged.master_key.clone();
    // Seed live with NEW master B + STALE relay token "tok-A", and staged with complete (B, "tok-B").
    creds.clear_staged_bundle().unwrap();
    creds
        .save_bundle_verified(&mk_b, Some("tok-A"), &dev_id)
        .unwrap();
    creds
        .stage_bundle_verified(&acct_b, &mk_b, Some("tok-B"), &dev_id)
        .unwrap();
    // Put keycheck on relay_b for acct_b so sync succeeds ONLY with "tok-B".
    let keys_b = mk_b.derive_keys();
    let kc_b = superapp_sync::encrypt_keycheck(
        &keys_b.enc_key,
        &keys_b.account_id,
        &superapp_sync::KeycheckSentinel::standard(),
    )
    .unwrap();
    {
        let rt = tokio::runtime::Runtime::new().unwrap();
        use superapp_sync::SyncTransport;
        rt.block_on(relay_b.transport().put_keycheck(
            "https://relay.example",
            &keys_b.account_id,
            &keys_b.auth_token,
            &keys_b.admin_token,
            Some("tok-B"),
            kc_b.clone(),
        ))
        .unwrap();
        let conn = open_sync_rw(&db_path).unwrap();
        let kc_sha = superapp_storage::sync_meta::sha256_bytes(&kc_b);
        conn.execute(
            "UPDATE sync_self SET keycheck_sha256 = ?1 WHERE id = 1",
            params![&kc_sha[..]],
        )
        .unwrap();
    }

    // Fail-closed check: a read error on `KEY_SYNC_STAGED_BUNDLE` MUST NOT accept mixed live bundle!
    creds.simulate_read_failure_for_key(KEY_SYNC_STAGED_BUNDLE, Some("keychain locked".into()));
    let eng_err = SyncEngine::start(
        cfg.clone(),
        Arc::clone(&creds) as Arc<dyn SyncCredentialStore>,
        Arc::new(relay_b.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert!(
        matches!(
            eng_err.sync_now_blocking().unwrap().state,
            SyncConnectionState::Error(_)
        ),
        "staged read error MUST fail closed instead of accepting mixed live bundle"
    );
    eng_err.shutdown();
    creds.simulate_read_failure_for_key(KEY_SYNC_STAGED_BUNDLE, None);

    // Normal recovery: MUST prefer complete staged `(B, "tok-B")`, promote `"tok-B"` into live
    // `KEY_SYNC_RELAY_TOKEN`, clear staged, and sync cleanly against `relay_b`!
    let eng_ok = SyncEngine::start(
        cfg,
        Arc::clone(&creds) as Arc<dyn SyncCredentialStore>,
        Arc::new(relay_b.transport()),
        Arc::new(|_| {}),
    )
    .unwrap();
    let h_ok = eng_ok.sync_now_blocking().unwrap();
    assert_eq!(h_ok.state, SyncConnectionState::Synced);
    let live_tok = creds.get_secret(KEY_SYNC_RELAY_TOKEN);
    assert_eq!(
        live_tok,
        superapp_sync::GetSecretResult::Found(zeroize::Zeroizing::new("tok-B".into())),
        "partial promotion recovery MUST overwrite stale live relay token with staged tok-B"
    );
    assert!(creds.load_staged_bundle().is_none());
    eng_ok.shutdown();
}

#[test]
fn ordinary_rotation_with_dead_lettered_baseline_never_retires_old_account() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-r3-3", &relay, false);
    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    a.set_pref("important", "\"keep-me\"", 1_700_000_001_000)
        .unwrap();
    a.engine().sync_now_blocking().unwrap();
    let old_acct = load_sync_self(&open_sync_rw(&a.db_path).unwrap())
        .unwrap()
        .account_id;

    // Inject permanent HTTP 400 on pushes to the new rotated account so baseline batches move to
    // `sync_local_dead_letter`, leaving `sync_outbox` empty and `backfill_done == 1`.
    relay.set_forced_push_error(Some((400, "permanent batch reject".into())));
    a.engine().rotate_sync_key_blocking(true).unwrap();
    relay.set_forced_push_error(None);

    let dead_count: i64 = open_sync_rw(&a.db_path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM sync_local_dead_letter", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(dead_count > 0, "baseline batch should have been dead-lettered");
    assert!(
        !relay.is_retired(&old_acct),
        "R3.3: ordinary rotation MUST NEVER retire old account when successor has dead-lettered baseline batches!"
    );
    assert!(
        a.creds.load_pending_retire().is_some(),
        "old account retirement MUST stay safely queued while dead letters remain"
    );
}

#[test]
fn rejoining_already_rebased_account_after_disconnect_preserves_post_baseline_edits() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-r3-4a", &relay, false);
    let b = TestNode::new("Fold", "hw-r3-4b", &relay, false);

    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    a.set_pref("doc_title", "\"V1-baseline\"", 1_700_000_001_000)
        .unwrap();
    a.engine().sync_now_blocking().unwrap();
    a.engine().rotate_and_rebase_clocks_blocking(true).unwrap();
    let tok_x = a.engine().export_pairing_token_blocking().unwrap();

    // B joins rebased X -> adopts baseline "V1-baseline" -> edits to "V2-post-rebase" -> pushes!
    b.engine()
        .confirm_join_blocking(
            tok_x.clone(),
            SyncJoinMode::UploadLocalChats,
            Some("Fold".into()),
        )
        .unwrap();
    assert_eq!(b.get_pref("doc_title").as_deref(), Some("\"V1-baseline\""));

    b.set_pref("doc_title", "\"V2-post-rebase\"", 1_700_000_005_000)
        .unwrap();
    b.engine().sync_now_blocking().unwrap();
    a.engine().sync_now_blocking().unwrap();
    assert_eq!(a.get_pref("doc_title").as_deref(), Some("\"V2-post-rebase\""));

    // B disconnects and rejoins the EXACT SAME rebased account X!
    b.engine().disconnect_blocking().unwrap();
    b.engine()
        .confirm_join_blocking(tok_x, SyncJoinMode::UploadLocalChats, Some("Fold".into()))
        .unwrap();
    b.engine().sync_now_blocking().unwrap();

    assert_eq!(
        b.get_pref("doc_title").as_deref(),
        Some("\"V2-post-rebase\""),
        "R3.4: rejoining an already-adopted rebased account MUST NOT roll back post-baseline edits!"
    );
}

#[test]
fn reimported_append_only_turns_converge_across_peers_in_all_orders() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("RotatorA", "hw-r3-5a", &relay, false);
    let b = TestNode::new("PeerB", "hw-r3-5b", &relay, false);
    let c = TestNode::new("PeerC", "hw-r3-5c", &relay, false);
    let d = TestNode::new("PeerD", "hw-r3-5d", &relay, false);

    for p in [&a.db_path, &b.db_path, &c.db_path, &d.db_path] {
        let conn = open_sync_rw(p).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_chats (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                created_ms INTEGER NOT NULL DEFAULT 0,
                updated_ms INTEGER NOT NULL DEFAULT 0,
                deleted_ms INTEGER
             );
             CREATE TABLE IF NOT EXISTS agent_chat_sync_scope (
                chat_id TEXT PRIMARY KEY,
                sync_excluded INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS agent_turns (
                id TEXT PRIMARY KEY,
                chat_id TEXT NOT NULL,
                run_id TEXT,
                seq INTEGER NOT NULL DEFAULT 0,
                role TEXT NOT NULL,
                stop_reason TEXT,
                text_preview TEXT NOT NULL DEFAULT '',
                content_json TEXT NOT NULL DEFAULT '[]',
                created_hlc INTEGER NOT NULL DEFAULT 0,
                created_ms INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();
    }

    // 1. Setup G1 with shared chat + baseline turn `t1`, synced to A, B, C, D.
    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("RotatorA".into()))
        .unwrap();
    let tok_g1 = a.engine().export_pairing_token_blocking().unwrap();
    {
        let conn = open_sync_rw(&a.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_001_000).unwrap();
        let h1 = stx.issue_hlc().unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_chats VALUES ('c1', 'Shared', 'claude', 1, 1, NULL)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "c1",
            vec![
                ("title", Value::String("Shared".into())),
                ("model", Value::String("claude".into())),
                ("created_ms", Value::from(1)),
                ("updated_ms", Value::from(1)),
                ("deleted_ms", Value::Null),
            ],
            Some("c1"),
        )
        .unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_turns VALUES ('t1', 'c1', NULL, 0, 'user', NULL, 'hello', '[]', ?1, 1)",
                params![h1],
            )
            .unwrap();
        let mut cols = std::collections::BTreeMap::new();
        cols.insert("chat_id".into(), Value::String("c1".into()));
        cols.insert("run_id".into(), Value::Null);
        cols.insert("seq".into(), Value::from(0));
        cols.insert("role".into(), Value::String("user".into()));
        cols.insert("stop_reason".into(), Value::Null);
        cols.insert("text_preview".into(), Value::String("hello".into()));
        cols.insert("content_json".into(), Value::String("[]".into()));
        cols.insert("created_hlc".into(), Value::from(h1));
        cols.insert("created_ms".into(), Value::from(1));
        stx.record_insert_row("agent_turns", "t1", cols, Some("c1"))
            .unwrap();
        stx.commit().unwrap();
    }
    a.engine().sync_now_blocking().unwrap();
    for node in [&b, &c, &d] {
        node.engine()
            .confirm_join_blocking(
                tok_g1.clone(),
                SyncJoinMode::UploadLocalChats,
                Some("Peer".into()),
            )
            .unwrap();
    }

    // 2. Rotator A creates rebased G2 WITHOUT seeing `t_late` (e.g. A rebased right before
    //    B, C, D synced `t_late` locally / on G1).
    a.engine().rotate_and_rebase_clocks_blocking(false).unwrap();
    let tok_g2 = a.engine().export_pairing_token_blocking().unwrap();

    // B writes `t_late` on G1 and pushes; C & D pull `t_late` from G1 so B, C, D ALL hold the
    // exact same immutable turn ID `t_late` absent from G2's baseline!
    {
        let conn = open_sync_rw(&b.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_002_000).unwrap();
        let hl = stx.issue_hlc().unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_turns VALUES ('t_late', 'c1', NULL, 1, 'user', NULL, 'late turn', '[]', ?1, 2)",
                params![hl],
            )
            .unwrap();
        let mut cols = std::collections::BTreeMap::new();
        cols.insert("chat_id".into(), Value::String("c1".into()));
        cols.insert("run_id".into(), Value::Null);
        cols.insert("seq".into(), Value::from(1));
        cols.insert("role".into(), Value::String("user".into()));
        cols.insert("stop_reason".into(), Value::Null);
        cols.insert("text_preview".into(), Value::String("late turn".into()));
        cols.insert("content_json".into(), Value::String("[]".into()));
        cols.insert("created_hlc".into(), Value::from(hl));
        cols.insert("created_ms".into(), Value::from(2));
        stx.record_insert_row("agent_turns", "t_late", cols, Some("c1"))
            .unwrap();
        stx.commit().unwrap();
    }
    b.engine().sync_now_blocking().unwrap();
    c.engine().sync_now_blocking().unwrap();
    d.engine().sync_now_blocking().unwrap();

    // 3. B, C, D all join rebased G2.
    for node in [&b, &c, &d] {
        node.engine()
            .confirm_join_blocking(
                tok_g2.clone(),
                SyncJoinMode::UploadLocalChats,
                Some("Peer".into()),
            )
            .unwrap();
    }

    // 4. Concurrent import: B imports `t_late` AND D ALSO imports `t_late` BEFORE seeing B's push
    //    (while C does NOT import at all!).
    relay.set_offline(true);
    let _ = b.engine().import_rebase_buffer_blocking();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let _ = d.engine().import_rebase_buffer_blocking();
    relay.set_offline(false);

    // Sync all 4 nodes twice so every peer exchanges both imports in arbitrary order.
    for _ in 0..2 {
        for node in [&b, &d, &c, &a] {
            node.engine().sync_now_blocking().unwrap();
        }
    }

    let get_hlc = |p: &std::path::Path| -> i64 {
        open_sync_rw(p)
            .unwrap()
            .query_row(
                "SELECT created_hlc FROM agent_turns WHERE id = 't_late'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let ha = get_hlc(&a.db_path);
    let hb = get_hlc(&b.db_path);
    let hc = get_hlc(&c.db_path);
    let hd = get_hlc(&d.db_path);
    assert!(ha > 0);
    assert_eq!(ha, hb, "A and B must converge on identical t_late.created_hlc");
    assert_eq!(hb, hc, "C (non-importer) must converge to identical t_late.created_hlc");
    assert_eq!(hc, hd, "D (concurrent importer) must converge to identical t_late.created_hlc");
}

#[test]
fn disconnect_then_download_only_rejoin_preserves_shared_chats_and_excludes_new_private_chats() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-r3-6a", &relay, false);
    let b = TestNode::new("Fold", "hw-r3-6b", &relay, false);

    for p in [&a.db_path, &b.db_path] {
        let conn = open_sync_rw(p).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_chats (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                created_ms INTEGER NOT NULL DEFAULT 0,
                updated_ms INTEGER NOT NULL DEFAULT 0,
                deleted_ms INTEGER
             );
             CREATE TABLE IF NOT EXISTS agent_chat_sync_scope (
                chat_id TEXT PRIMARY KEY,
                sync_excluded INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();
    }

    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    let tok = a.engine().export_pairing_token_blocking().unwrap();

    // A authors and pushes `chat-shared` (100% own history -> hits local echo on pull!).
    {
        let conn = open_sync_rw(&a.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_001_000).unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_chats VALUES ('chat-shared', 'Original', 'claude', 1700000001000, 1700000001000, NULL)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "chat-shared",
            vec![
                ("title", Value::String("Original".into())),
                ("model", Value::String("claude".into())),
                ("created_ms", Value::from(1_700_000_001_000i64)),
                ("updated_ms", Value::from(1_700_000_001_000i64)),
                ("deleted_ms", Value::Null),
            ],
            Some("chat-shared"),
        )
        .unwrap();
        stx.commit().unwrap();
    }
    a.engine().sync_now_blocking().unwrap();
    b.engine()
        .confirm_join_blocking(
            tok.clone(),
            SyncJoinMode::UploadLocalChats,
            Some("Fold".into()),
        )
        .unwrap();

    // A disconnects, then creates a new private chat while disconnected.
    a.engine().disconnect_blocking().unwrap();
    {
        let conn = open_sync_rw(&a.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_010_000).unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_chats VALUES ('chat-private-offline', 'Secret', 'claude', 1700000010000, 1700000010000, NULL)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "chat-private-offline",
            vec![
                ("title", Value::String("Secret".into())),
                ("model", Value::String("claude".into())),
                ("created_ms", Value::from(1_700_000_010_000i64)),
                ("updated_ms", Value::from(1_700_000_010_000i64)),
                ("deleted_ms", Value::Null),
            ],
            Some("chat-private-offline"),
        )
        .unwrap();
        stx.commit().unwrap();
    }

    // A rejoins its OWN account in DownloadOnly mode!
    a.engine()
        .confirm_join_blocking(tok, SyncJoinMode::DownloadOnly, Some("MacBook".into()))
        .unwrap();

    let conn_a = open_sync_rw(&a.db_path).unwrap();
    let shared_excl: i64 = conn_a
        .query_row(
            "SELECT COALESCE((SELECT sync_excluded FROM agent_chat_sync_scope WHERE chat_id = 'chat-shared'), 0)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        shared_excl, 0,
        "R3.6: previously shared own-authored chat MUST stay sync_excluded = 0 across Disconnect -> DownloadOnly rejoin!"
    );

    let priv_excl: i64 = conn_a
        .query_row(
            "SELECT COALESCE((SELECT sync_excluded FROM agent_chat_sync_scope WHERE chat_id = 'chat-private-offline'), 0)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        priv_excl, 1,
        "chat created while disconnected MUST be marked sync_excluded = 1 on DownloadOnly rejoin!"
    );

    // Subsequent edit to `chat-shared` on A MUST still emit to outbox and replicate to B,
    // while `chat-private-offline` MUST NEVER reach B!
    {
        let mut stx = SyncTx::begin(&conn_a, 1_700_000_020_000).unwrap();
        stx.conn()
            .execute(
                "UPDATE agent_chats SET title = 'RenamedAfterRejoin', updated_ms = 1700000020000 WHERE id = 'chat-shared'",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "chat-shared",
            vec![
                ("title", Value::String("RenamedAfterRejoin".into())),
                ("updated_ms", Value::from(1_700_000_020_000i64)),
            ],
            Some("chat-shared"),
        )
        .unwrap();
        stx.commit().unwrap();
    }
    a.engine().sync_now_blocking().unwrap();
    b.engine().sync_now_blocking().unwrap();

    let conn_b = open_sync_rw(&b.db_path).unwrap();
    let b_title: String = conn_b
        .query_row(
            "SELECT title FROM agent_chats WHERE id = 'chat-shared'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(b_title, "RenamedAfterRejoin");

    let b_has_priv: i64 = conn_b
        .query_row(
            "SELECT COUNT(*) FROM agent_chats WHERE id = 'chat-private-offline'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(b_has_priv, 0);
}

#[test]
fn disconnected_rename_survives_download_only_device_ack_and_later_rebase() {
    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-r4-1a", &relay, false);
    let b = TestNode::new("Fold", "hw-r4-1b", &relay, false);

    for p in [&a.db_path, &b.db_path] {
        let conn = open_sync_rw(p).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_chats (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                created_ms INTEGER NOT NULL DEFAULT 0,
                updated_ms INTEGER NOT NULL DEFAULT 0,
                deleted_ms INTEGER
             );
             CREATE TABLE IF NOT EXISTS agent_chat_sync_scope (
                chat_id TEXT PRIMARY KEY,
                sync_excluded INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();
    }

    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    let tok1 = a.engine().export_pairing_token_blocking().unwrap();
    {
        let conn = open_sync_rw(&a.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_001_000).unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_chats VALUES ('c1', 'Orig', 'claude', 1, 1, NULL)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "c1",
            vec![
                ("title", Value::String("Orig".into())),
                ("model", Value::String("claude".into())),
                ("created_ms", Value::from(1)),
                ("updated_ms", Value::from(1)),
                ("deleted_ms", Value::Null),
            ],
            Some("c1"),
        )
        .unwrap();
        stx.commit().unwrap();
    }
    a.engine().sync_now_blocking().unwrap();
    b.engine()
        .confirm_join_blocking(
            tok1.clone(),
            SyncJoinMode::UploadLocalChats,
            Some("Fold".into()),
        )
        .unwrap();

    // Exact R4.1 repro:
    // 1. B disconnects -> renames shared chat `c1` locally (no outbox row written while disconnected).
    b.engine().disconnect_blocking().unwrap();
    {
        let conn = open_sync_rw(&b.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_005_000).unwrap();
        stx.conn()
            .execute(
                "UPDATE agent_chats SET title = 'DisconnectedRename', updated_ms = 5 WHERE id = 'c1'",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "c1",
            vec![
                ("title", Value::String("DisconnectedRename".into())),
                ("updated_ms", Value::from(5)),
            ],
            Some("c1"),
        )
        .unwrap();
        stx.commit().unwrap();
    }

    // 2. B rejoins SAME account in DownloadOnly mode: backfill_done=1, AND `sync_devices` ACK
    //    advances `last_synced_hlc` PAST the rename!
    b.engine()
        .confirm_join_blocking(tok1, SyncJoinMode::DownloadOnly, Some("Fold".into()))
        .unwrap();
    b.engine().sync_now_blocking().unwrap();

    // 3. A runs Rotate & Rebase Clocks (baseline still has "Orig") -> B joins rebased successor.
    a.engine().rotate_and_rebase_clocks_blocking(true).unwrap();
    let tok_rebased = a.engine().export_pairing_token_blocking().unwrap();
    let h_b = b
        .engine()
        .confirm_join_blocking(
            tok_rebased,
            SyncJoinMode::UploadLocalChats,
            Some("Fold".into()),
        )
        .unwrap();
    assert_eq!(
        h_b.rebase_buffer_count, 1,
        "R4.1: per-cell unsynced disconnected rename MUST still be captured after unrelated sync_devices ACK!"
    );

    // 4. Importing B's recovery buffer replicates "DisconnectedRename" to A!
    b.engine().import_rebase_buffer_blocking().unwrap();
    b.engine().sync_now_blocking().unwrap();
    a.engine().sync_now_blocking().unwrap();
    let a_title: String = open_sync_rw(&a.db_path)
        .unwrap()
        .query_row("SELECT title FROM agent_chats WHERE id = 'c1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(a_title, "DisconnectedRename");
}

#[test]
fn download_only_reconnect_filters_mixed_and_multipart_outbox_units_atomically() {
    use superapp_storage::sync_meta::partition_ops_into_atomic_batches;

    let relay = InMemoryRelay::new(None);
    let a = TestNode::new("MacBook", "hw-r4-2a", &relay, false);
    let b = TestNode::new("Fold", "hw-r4-2b", &relay, false);

    for p in [&a.db_path, &b.db_path] {
        let conn = open_sync_rw(p).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_chats (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                created_ms INTEGER NOT NULL DEFAULT 0,
                updated_ms INTEGER NOT NULL DEFAULT 0,
                deleted_ms INTEGER
             );
             CREATE TABLE IF NOT EXISTS agent_chat_sync_scope (
                chat_id TEXT PRIMARY KEY,
                sync_excluded INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();
    }

    a.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("MacBook".into()))
        .unwrap();
    let tok = a.engine().export_pairing_token_blocking().unwrap();
    {
        let conn = open_sync_rw(&a.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_001_000).unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_chats VALUES ('c_shared', 'Before', 'claude', 1, 1, NULL)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "c_shared",
            vec![
                ("title", Value::String("Before".into())),
                ("model", Value::String("claude".into())),
                ("created_ms", Value::from(1)),
                ("updated_ms", Value::from(1)),
                ("deleted_ms", Value::Null),
            ],
            Some("c_shared"),
        )
        .unwrap();
        stx.commit().unwrap();
    }
    a.engine().sync_now_blocking().unwrap();
    b.engine()
        .confirm_join_blocking(
            tok.clone(),
            SyncJoinMode::UploadLocalChats,
            Some("Fold".into()),
        )
        .unwrap();

    // Queue a mixed MULTI-PART atomic group in A's outbox (>250 KiB compressed, so part_count >= 2)
    // combining:
    //  - allowed `app_prefs` ops (random-looking incompressible payload so multipart splits!),
    //  - an allowed edit to `c_shared`, AND
    //  - an unacked new private chat `c_private` that DownloadOnly reconnect will mark excluded!
    let acct_id = load_sync_self(&open_sync_rw(&a.db_path).unwrap())
        .unwrap()
        .account_id;
    let dev_id = a.device_id();
    {
        let conn = open_sync_rw(&a.db_path).unwrap();
        // Create `c_private` locally (synced=0, never pushed -> DownloadOnly will mark excluded!).
        let mut stx = SyncTx::begin(&conn, 1_700_000_002_000).unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_chats VALUES ('c_private', 'Secret', 'claude', 1700000002000, 1700000002000, NULL)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "c_private",
            vec![
                ("title", Value::String("Secret".into())),
                ("model", Value::String("claude".into())),
                ("created_ms", Value::from(1_700_000_002_000i64)),
                ("updated_ms", Value::from(1_700_000_002_000i64)),
                ("deleted_ms", Value::Null),
            ],
            Some("c_private"),
        )
        .unwrap();
        stx.commit().unwrap();
        // Clear auto-enqueued single batch and replace with ONE mixed multi-part group!
        conn.execute(
            "DELETE FROM sync_outbox WHERE account_id = ?1",
            params![&acct_id],
        )
        .unwrap();

        let sr = load_sync_self(&conn).unwrap();
        let base_hlc = hlc_pack(1_700_000_003_000, 1).unwrap().max(sr.last_hlc + 1);
        // Deterministic pseudo-random high-entropy strings (220 KiB x 2, ~165 KiB compressed each)
        // to exceed MAX_SINGLE_BATCH_COMPRESSED_BYTES (256 KiB) and force part_count >= 2.
        let make_blob = |seed: u64| -> String {
            const ALPH: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut x = seed;
            let mut s = String::with_capacity(220_000);
            for _ in 0..220_000 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let ch = ALPH[((x >> 56) as usize) & 63] as char;
                s.push(ch);
            }
            serde_json::to_string(&s).unwrap()
        };
        let mixed_ops = vec![
            SyncOp::SetCols {
                tbl: "app_prefs".into(),
                row_id: "big_allowed_1".into(),
                cells: vec![
                    LwwCell {
                        col: "value_json".into(),
                        val: Value::String(make_blob(1)),
                        hlc: base_hlc + 1,
                        writer_origin: None,
                    },
                    LwwCell {
                        col: "updated_ms".into(),
                        val: Value::from(1_700_000_003_000i64),
                        hlc: base_hlc + 1,
                        writer_origin: None,
                    },
                ],
            },
            SyncOp::SetCols {
                tbl: "agent_chats".into(),
                row_id: "c_private".into(),
                cells: vec![
                    LwwCell {
                        col: "title".into(),
                        val: Value::String("Secret".into()),
                        hlc: base_hlc + 2,
                        writer_origin: None,
                    },
                    LwwCell {
                        col: "model".into(),
                        val: Value::String("claude".into()),
                        hlc: base_hlc + 2,
                        writer_origin: None,
                    },
                    LwwCell {
                        col: "created_ms".into(),
                        val: Value::from(1_700_000_002_000i64),
                        hlc: base_hlc + 2,
                        writer_origin: None,
                    },
                    LwwCell {
                        col: "updated_ms".into(),
                        val: Value::from(1_700_000_002_000i64),
                        hlc: base_hlc + 2,
                        writer_origin: None,
                    },
                    LwwCell {
                        col: "deleted_ms".into(),
                        val: Value::Null,
                        hlc: base_hlc + 2,
                        writer_origin: None,
                    },
                ],
            },
            SyncOp::SetCols {
                tbl: "app_prefs".into(),
                row_id: "big_allowed_2".into(),
                cells: vec![
                    LwwCell {
                        col: "value_json".into(),
                        val: Value::String(make_blob(2)),
                        hlc: base_hlc + 3,
                        writer_origin: None,
                    },
                    LwwCell {
                        col: "updated_ms".into(),
                        val: Value::from(1_700_000_003_000i64),
                        hlc: base_hlc + 3,
                        writer_origin: None,
                    },
                ],
            },
            SyncOp::SetCols {
                tbl: "agent_chats".into(),
                row_id: "c_shared".into(),
                cells: vec![
                    LwwCell {
                        col: "title".into(),
                        val: Value::String("SharedUpdated".into()),
                        hlc: base_hlc + 4,
                        writer_origin: None,
                    },
                    LwwCell {
                        col: "updated_ms".into(),
                        val: Value::from(1_700_000_003_000i64),
                        hlc: base_hlc + 4,
                        writer_origin: None,
                    },
                ],
            },
        ];
        let parts =
            partition_ops_into_atomic_batches(&mixed_ops, &dev_id, sr.local_origin_seq, base_hlc + 5)
                .unwrap();
        assert!(
            parts.len() >= 2,
            "test setup must produce a multi-part group (got {} parts)",
            parts.len()
        );
        let mut max_seq = sr.local_origin_seq;
        for part in parts {
            max_seq = part.batch.origin_seq;
            conn.execute(
                "INSERT INTO sync_outbox (
                    account_id, sync_epoch, group_id, batch_id, origin, origin_seq,
                    created_hlc, payload_compressed, canonical_sha256
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    &acct_id,
                    sr.sync_epoch,
                    &part.batch.group_id,
                    &part.batch.batch_id,
                    &part.batch.origin,
                    part.batch.origin_seq,
                    part.batch.created_hlc,
                    &part.compressed,
                    &part.canonical_sha256[..],
                ],
            )
            .unwrap();
        }
        conn.execute(
            "UPDATE sync_self SET local_origin_seq = ?1, last_hlc = ?2 WHERE id = 1",
            params![max_seq, base_hlc + 5],
        )
        .unwrap();
    }

    // Disconnect and rejoin SAME account in DownloadOnly mode!
    a.engine().disconnect_blocking().unwrap();
    a.engine()
        .confirm_join_blocking(tok, SyncJoinMode::DownloadOnly, Some("MacBook".into()))
        .unwrap();
    a.engine().sync_now_blocking().unwrap();
    b.engine().sync_now_blocking().unwrap();

    // Verify B received BOTH allowed edits (pref + shared chat), NEVER received `c_private`,
    // AND has ZERO stuck multipart rows in `sync_staging`!
    let conn_b = open_sync_rw(&b.db_path).unwrap();
    let b_shared_title: String = conn_b
        .query_row(
            "SELECT title FROM agent_chats WHERE id = 'c_shared'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        b_shared_title, "SharedUpdated",
        "R4.2: filtering mixed multipart outbox unit MUST preserve allowed shared-chat edits!"
    );
    assert!(
        b.get_pref("big_allowed_1").is_some() && b.get_pref("big_allowed_2").is_some(),
        "R4.2: filtering mixed multipart outbox unit MUST preserve allowed app_prefs!"
    );
    let b_has_priv: i64 = conn_b
        .query_row(
            "SELECT COUNT(*) FROM agent_chats WHERE id = 'c_private'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(b_has_priv, 0, "excluded private chat MUST NOT be uploaded");
    let b_staged: i64 = conn_b
        .query_row("SELECT COUNT(*) FROM sync_staging", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        b_staged, 0,
        "R4.2: rebuilt multipart group MUST be complete with ZERO wedged sync_staging rows on peers!"
    );
}

#[test]
fn equal_hlc_lower_writer_tie_never_marks_higher_writer_local_winner_synced() {
    let relay = InMemoryRelay::new(None);
    let n1 = TestNode::new("Node1", "hw-r5-a", &relay, false);
    let n2 = TestNode::new("Node2", "hw-r5-b", &relay, false);

    // Deterministically assign `low` (`device_id_low < device_id_high`) and `high`.
    let (low, high) = if n1.device_id() < n2.device_id() {
        (&n1, &n2)
    } else {
        (&n2, &n1)
    };
    assert!(low.device_id() < high.device_id());

    for p in [&low.db_path, &high.db_path] {
        let conn = open_sync_rw(p).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_chats (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                created_ms INTEGER NOT NULL DEFAULT 0,
                updated_ms INTEGER NOT NULL DEFAULT 0,
                deleted_ms INTEGER
             );
             CREATE TABLE IF NOT EXISTS agent_chat_sync_scope (
                chat_id TEXT PRIMARY KEY,
                sync_excluded INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();
    }

    low.engine()
        .create_account_blocking("https://relay.example".into(), None, Some("Low".into()))
        .unwrap();
    let tok1 = low.engine().export_pairing_token_blocking().unwrap();
    {
        let conn = open_sync_rw(&low.db_path).unwrap();
        let mut stx = SyncTx::begin(&conn, 1_700_000_001_000).unwrap();
        stx.conn()
            .execute(
                "INSERT INTO agent_chats VALUES ('c1', 'Initial', 'claude', 1, 1, NULL)",
                [],
            )
            .unwrap();
        stx.record_set_cols(
            "agent_chats",
            "c1",
            vec![
                ("title", Value::String("Initial".into())),
                ("model", Value::String("claude".into())),
                ("created_ms", Value::from(1)),
                ("updated_ms", Value::from(1)),
                ("deleted_ms", Value::Null),
            ],
            Some("c1"),
        )
        .unwrap();
        stx.commit().unwrap();
    }
    low.engine().sync_now_blocking().unwrap();
    high.engine()
        .confirm_join_blocking(
            tok1.clone(),
            SyncJoinMode::UploadLocalChats,
            Some("High".into()),
        )
        .unwrap();

    // Exact R5 repro:
    // 1. `high` disconnects and writes `title = "HighLocalWinner"` at exact HLC `H` (strictly
    //    above the initial chat HLC, synced = 0, no outbox).
    high.engine().disconnect_blocking().unwrap();
    let max_cur_hlc = load_sync_self(&open_sync_rw(&low.db_path).unwrap())
        .unwrap()
        .last_hlc
        .max(
            load_sync_self(&open_sync_rw(&high.db_path).unwrap())
                .unwrap()
                .last_hlc,
        );
    let shared_h = max_cur_hlc + 10;
    {
        let conn = open_sync_rw(&high.db_path).unwrap();
        let high_dev = high.device_id();
        conn.execute(
            "UPDATE agent_chats SET title = 'HighLocalWinner', updated_ms = 50 WHERE id = 'c1'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE sync_col_hlc SET hlc = ?1, writer_origin = ?2, synced = 0
             WHERE tbl = 'agent_chats' AND row_id = 'c1' AND col = 'title'",
            params![shared_h, &high_dev],
        )
        .unwrap();
        conn.execute(
            "UPDATE sync_self SET last_hlc = MAX(last_hlc, ?1) WHERE id = 1",
            params![shared_h],
        )
        .unwrap();
    }

    // 2. `low` (device_id < high.device_id) independently publishes `title = "LowRemoteLoser"`
    //    at the EXACT SAME HLC `H`!
    {
        let conn = open_sync_rw(&low.db_path).unwrap();
        let sr = load_sync_self(&conn).unwrap();
        let low_dev = low.device_id();
        conn.execute(
            "UPDATE agent_chats SET title = 'LowRemoteLoser', updated_ms = 50 WHERE id = 'c1'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE sync_col_hlc SET hlc = ?1, writer_origin = ?2, synced = 0
             WHERE tbl = 'agent_chats' AND row_id = 'c1' AND col = 'title'",
            params![shared_h, &low_dev],
        )
        .unwrap();
        let batch = SyncBatch {
            v: 1,
            batch_id: new_uuidv7(),
            origin: low_dev.clone(),
            origin_seq: sr.local_origin_seq + 1,
            created_hlc: shared_h,
            group_id: None,
            part_index: 0,
            part_count: 1,
            ops: vec![SyncOp::SetCols {
                tbl: "agent_chats".into(),
                row_id: "c1".into(),
                cells: vec![LwwCell {
                    col: "title".into(),
                    val: Value::String("LowRemoteLoser".into()),
                    hlc: shared_h,
                    writer_origin: None,
                }],
            }],
        };
        let (comp, sha, _) = compress_batch(&batch).unwrap();
        conn.execute(
            "INSERT INTO sync_outbox (
                account_id, sync_epoch, group_id, batch_id, origin, origin_seq,
                created_hlc, payload_compressed, canonical_sha256
             ) VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                &sr.account_id,
                sr.sync_epoch,
                &batch.batch_id,
                &low_dev,
                batch.origin_seq,
                shared_h,
                &comp,
                &sha[..],
            ],
        )
        .unwrap();
        conn.execute(
            "UPDATE sync_self SET local_origin_seq = ?1, last_hlc = MAX(last_hlc, ?2) WHERE id = 1",
            params![batch.origin_seq, shared_h],
        )
        .unwrap();
    }
    low.engine().sync_now_blocking().unwrap();

    // 3. `high` reconnects in DownloadOnly mode and pulls `low`'s losing equal-HLC batch.
    high.engine()
        .confirm_join_blocking(tok1, SyncJoinMode::DownloadOnly, Some("High".into()))
        .unwrap();
    high.engine().sync_now_blocking().unwrap();

    // Verify `high` retained "HighLocalWinner" AND `synced` stayed 0 (NOT falsely marked 1!).
    {
        let conn = open_sync_rw(&high.db_path).unwrap();
        let (title, synced): (String, i64) = conn
            .query_row(
                "SELECT c.title, h.synced
                 FROM agent_chats c
                 JOIN sync_col_hlc h ON h.tbl = 'agent_chats' AND h.row_id = c.id AND h.col = 'title'
                 WHERE c.id = 'c1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(title, "HighLocalWinner");
        assert_eq!(
            synced, 0,
            "R5: losing lower-writer equal-HLC tie MUST NOT mark higher-writer local winner synced!"
        );
    }

    // 4. `low` rebases clocks (baseline has "LowRemoteLoser") -> `high` joins rebased successor.
    low.engine().rotate_and_rebase_clocks_blocking(true).unwrap();
    let tok_rebased = low.engine().export_pairing_token_blocking().unwrap();
    let h_high = high
        .engine()
        .confirm_join_blocking(
            tok_rebased,
            SyncJoinMode::UploadLocalChats,
            Some("High".into()),
        )
        .unwrap();
    assert_eq!(
        h_high.rebase_buffer_count, 1,
        "R5: unuploaded higher-writer equal-HLC edit MUST be captured in rebase recovery buffer!"
    );

    // 5. Importing replicates "HighLocalWinner" to `low`!
    high.engine().import_rebase_buffer_blocking().unwrap();
    high.engine().sync_now_blocking().unwrap();
    low.engine().sync_now_blocking().unwrap();
    let low_title: String = open_sync_rw(&low.db_path)
        .unwrap()
        .query_row("SELECT title FROM agent_chats WHERE id = 'c1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(low_title, "HighLocalWinner");
}
