//! Background `SyncEngine` actor (`crates/sync/src/engine.rs`).
//!
//! Responsibilities:
//! - Single-process advisory file lock (`.superapp.sync.lock`) + in-process path singleton guard.
//! - Startup hardware/keystore clone check and startup/restore catch-up sweep barrier.
//! - Epoch-fenced account transitions (`CreateAccount`, `PreviewJoin`, `ConfirmJoin`,
//!   `Disconnect`, `RotateSyncKey`, `RotateAndRebaseClocks`, `RetryQuarantined`, `ShareLocalChat`).
//! - Pull -> Backfill -> Push synchronization loop with pinned keycheck verification,
//!   `409` PITR deduped recovery, `410 account_retired` pause, whole-group dead-lettering,
//!   and WebSocket Hibernation real-time peer notifications.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use superapp_core::{
    AppRegistry, SyncConnectionState, SyncDeviceRecord, SyncHydration, SyncJoinPreview,
    SyncSecretHandle, default_registry,
};
use superapp_storage::open_sync_rw;
use superapp_storage::sync_meta::{
    ApplyBatchInput, ApplyBatchOutcome, BackfillStep, MAX_BATCH_DECOMPRESSED_BYTES,
    MAX_PUSH_WIRE_BYTES, QUARANTINE_MULTIPART_JSON_PREFIX, RelayPresenceSet, SyncBatch, SyncOp,
    SyncSelfRow, SyncTx, activate_download_only_scope_on_tx,
    activate_download_only_scope_same_account_on_tx, adopt_verified_rebase_baseline_on_tx,
    apply_verified_batch, backfill_next_chunk, begin_immediate_retry, compress_batch,
    compute_rebase_baseline_commitment, count_rebase_buffer, decompress_batch_bounded,
    discard_rebase_buffer, exact_push_wire_bytes, generate_device_id, hex_encode,
    import_rebase_buffer_with_fresh_clocks, init_sync_schema, load_sync_self,
    mark_batch_ops_synced_on_tx, rebase_local_clocks_and_stage_account,
    record_adopted_rebase_account_on_tx, replay_complete_staged_groups, replay_deferred_ops,
    restamp_non_excluded_outbox_for_same_account_on_tx, rotate_device_identity_and_restamp_outbox,
    sha256_bytes, share_local_chat_to_sync, table_exists,
};
use tokio::sync::{mpsc, oneshot};
use zeroize::Zeroizing;

use crate::credentials::{
    GetSecretResult, KEY_SYNC_DEVICE_ID, PendingRetireAccount, ResolvedAccountBundle,
    SyncCredentialStore,
};
use crate::crypto::{
    DerivedSyncKeys, KeycheckSentinel, PairingToken, SyncMasterKey, decrypt_batch_payload,
    decrypt_keycheck, encrypt_batch_payload, encrypt_keycheck, validate_relay_url,
};
use crate::protocol::{
    MAX_BATCHES_PER_PULL, MAX_BATCHES_PER_PUSH, MAX_PULL_BODY_BYTES, PushBatchItem, RelayError,
};
use crate::transport::{SyncTransport, WsEvent};

static ACTIVE_ENGINE_PATHS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

fn active_paths() -> &'static Mutex<HashSet<PathBuf>> {
    ACTIVE_ENGINE_PATHS.get_or_init(|| Mutex::new(HashSet::new()))
}

struct SyncProcessLock {
    canonical_db: PathBuf,
    _file: std::fs::File,
}

impl SyncProcessLock {
    fn acquire(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let canonical_db = std::fs::canonicalize(db_path).unwrap_or_else(|_| db_path.to_path_buf());
        {
            let mut guard = active_paths().lock().unwrap_or_else(|e| e.into_inner());
            if guard.contains(&canonical_db) {
                return Err(format!(
                    "SyncEngine is already running for {}",
                    canonical_db.display()
                ));
            }
            guard.insert(canonical_db.clone());
        }

        let lock_path = db_path.with_file_name(".superapp.sync.lock");
        let file = match std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
        {
            Ok(f) => f,
            Err(e) => {
                active_paths()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&canonical_db);
                return Err(format!("failed to open sync lockfile: {e}"));
            }
        };

        if let Err(e) = file.try_lock() {
            active_paths()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&canonical_db);
            return Err(format!("another Superapp process holds the sync lock: {e}"));
        }

        Ok(Self {
            canonical_db,
            _file: file,
        })
    }
}

impl Drop for SyncProcessLock {
    fn drop(&mut self) {
        let _ = self._file.unlock();
        active_paths()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.canonical_db);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncJoinMode {
    UploadLocalChats,
    DownloadOnly,
}

#[derive(Clone, Debug)]
pub struct SyncEngineConfig {
    pub db_path: PathBuf,
    pub default_device_name: String,
    pub platform_label: String,
    pub install_fp: String,
    /// Optional custom AppRegistry (defaults to `superapp_core::default_registry()`).
    pub registry: Option<Arc<AppRegistry>>,
    /// Set false in deterministic tests to drive sync explicitly without background timers.
    pub enable_background_ws: bool,
}

impl SyncEngineConfig {
    pub fn new(
        db_path: PathBuf,
        default_device_name: impl Into<String>,
        platform_label: impl Into<String>,
        install_fp: impl Into<String>,
    ) -> Self {
        Self {
            db_path,
            default_device_name: default_device_name.into(),
            platform_label: platform_label.into(),
            install_fp: install_fp.into(),
            registry: None,
            enable_background_ws: true,
        }
    }
}

/// Snapshot alias matching `superapp_core::SyncHydration`.
pub type SyncStatusSnapshot = SyncHydration;

pub enum SyncCommand {
    SyncNow {
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    CreateAccount {
        relay_url: String,
        relay_access_token: Option<Zeroizing<String>>,
        device_name: Option<String>,
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    PreviewJoin {
        pairing_token: Zeroizing<String>,
        preview_handle: SyncSecretHandle,
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncJoinPreview, String>>>,
    },
    ConfirmJoin {
        pairing_token: Zeroizing<String>,
        mode: SyncJoinMode,
        device_name: Option<String>,
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    Disconnect {
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    SaveDeviceName {
        name: String,
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    RotateSyncKey {
        retire_old_account: bool,
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    RotateAndRebaseClocks {
        retire_old_account: bool,
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    RetryQuarantined {
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    ShareLocalChat {
        chat_id: String,
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    ImportRebaseBuffer {
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    DiscardRebaseBuffer {
        effect_id: Option<u64>,
        reply: Option<oneshot::Sender<Result<SyncHydration, String>>>,
    },
    ExportPairingToken {
        reply: oneshot::Sender<Result<Zeroizing<String>, String>>,
    },
    Shutdown,
}

#[derive(Clone, Debug)]
pub enum SyncEvent {
    Hydrated(Box<SyncHydration>),
    RemoteApplied {
        touched_tables: BTreeSet<String>,
        touched_chat_ids: BTreeSet<String>,
    },
    CatchupComplete {
        device_id: String,
    },
    DeviceIdentityRotated {
        old_device_id: String,
        new_device_id: String,
    },
    JoinPreviewReady {
        preview: SyncJoinPreview,
        effect_id: Option<u64>,
    },
    EffectOutcome {
        effect_id: u64,
        ok: bool,
        detail: String,
    },
}

/// Handle to a running background `SyncEngine` actor.
pub struct SyncEngine {
    cmd_tx: mpsc::UnboundedSender<SyncCommand>,
    runtime_thread: Option<std::thread::JoinHandle<()>>,
    /// True at startup if a sync account was already configured (so `AgentEngine` MUST defer
    /// durable `sweep_interrupted_runs` until `SyncEvent::CatchupComplete` arrives!).
    pub startup_catchup_required: bool,
    pub initial_device_id: String,
}

impl SyncEngine {
    /// Starts the background `SyncEngine` actor on its own Tokio runtime thread.
    ///
    /// Runs `init_sync_schema`, startup hardware/keystore clone check, and records whether
    /// `startup_catchup_required` is true BEFORE returning so callers can gate `AgentEngine::start()`.
    pub fn start(
        config: SyncEngineConfig,
        cred_store: Arc<dyn SyncCredentialStore>,
        transport: Arc<dyn SyncTransport>,
        on_event: Arc<dyn Fn(SyncEvent) + Send + Sync + 'static>,
    ) -> Result<Self, String> {
        let process_lock = SyncProcessLock::acquire(&config.db_path)?;

        // Perform synchronous startup schema init & hardware/keystore clone check before spawning.
        let (startup_catchup_required, initial_device_id, startup_rotation) = {
            let conn = open_sync_rw(&config.db_path).map_err(|e| e.to_string())?;
            init_sync_schema(&conn, &config.default_device_name, &config.install_fp)
                .map_err(|e| e.to_string())?;
            let mut self_row = load_sync_self(&conn).map_err(|e| e.to_string())?;

            let mut rotated: Option<(String, String)> = None;
            let hw_mismatch = !self_row.install_fp.is_empty()
                && !config.install_fp.is_empty()
                && self_row.install_fp != config.install_fp;
            let ks_invalidated = matches!(
                cred_store.get_secret(KEY_SYNC_DEVICE_ID),
                GetSecretResult::KeyInvalidated(_)
            );

            if hw_mismatch || ks_invalidated {
                let was_pending_rebase = self_row.pending_rebase_finalize;
                let new_dev = generate_device_id().map_err(|e| e.to_string())?;
                if ks_invalidated {
                    // Fail-closed durability (§3.1 / §3.5): delete stale undecryptable keystore
                    // entry and durably write + read-back verify the replacement device_id BEFORE
                    // rotating `sync_self.device_id`!
                    cred_store.delete_secret(KEY_SYNC_DEVICE_ID)?;
                    cred_store.set_secret_verified(KEY_SYNC_DEVICE_ID, &new_dev)?;
                } else {
                    cred_store.set_secret_verified(KEY_SYNC_DEVICE_ID, &new_dev)?;
                }
                let now_ms = Utc::now().timestamp_millis();
                let (old_dev, _) = rotate_device_identity_and_restamp_outbox(
                    &conn,
                    &new_dev,
                    &config.install_fp,
                    now_ms,
                )
                .map_err(|e| e.to_string())?;
                if was_pending_rebase {
                    // Clone occurred mid-rebase before PUT /keycheck sealed; discard any staged
                    // credentials/retirement so the clone never touches the source device's DOs.
                    let _ = cred_store.clear_staged_bundle();
                    let _ = cred_store.clear_pending_retire();
                }
                self_row = load_sync_self(&conn).map_err(|e| e.to_string())?;
                rotated = Some((old_dev, new_dev));
            } else {
                if self_row.install_fp.is_empty() && !config.install_fp.is_empty() {
                    let _ = conn.execute(
                        "UPDATE sync_self SET install_fp = ?1 WHERE id = 1",
                        params![&config.install_fp],
                    );
                }
                if matches!(
                    cred_store.get_secret(KEY_SYNC_DEVICE_ID),
                    GetSecretResult::NotFound
                ) {
                    if self_row.account_id.is_empty() {
                        let _ =
                            cred_store.set_secret_verified(KEY_SYNC_DEVICE_ID, &self_row.device_id);
                    } else {
                        cred_store.set_secret_verified(KEY_SYNC_DEVICE_ID, &self_row.device_id)?;
                    }
                }
            }

            let catchup_needed = !self_row.account_id.is_empty();
            (catchup_needed, self_row.device_id, rotated)
        };

        if let Some((old_device_id, new_device_id)) = startup_rotation {
            on_event(SyncEvent::DeviceIdentityRotated {
                old_device_id,
                new_device_id,
            });
        }

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let on_event_bg = Arc::clone(&on_event);

        let runtime_thread = std::thread::Builder::new()
            .name("superapp-sync-engine".into())
            .spawn(move || {
                let _lock = process_lock;
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("sync engine tokio runtime");
                rt.block_on(async move {
                    let mut actor = SyncActor::new(
                        config,
                        cred_store,
                        transport,
                        on_event_bg,
                        startup_catchup_required,
                    );
                    actor.run(cmd_rx).await;
                });
            })
            .map_err(|e| format!("failed to spawn sync engine thread: {e}"))?;

        Ok(Self {
            cmd_tx,
            runtime_thread: Some(runtime_thread),
            startup_catchup_required,
            initial_device_id,
        })
    }

    pub fn send(&self, cmd: SyncCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// Wakes `SyncEngine` to pull & push immediately (non-blocking, safe from any thread).
    pub fn kick(&self) {
        let _ = self.cmd_tx.send(SyncCommand::SyncNow { reply: None });
    }

    /// Synchronously executes one pull+backfill+push cycle and returns updated [`SyncHydration`].
    pub fn sync_now_blocking(&self) -> Result<SyncHydration, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::SyncNow { reply: Some(tx) })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn create_account_blocking(
        &self,
        relay_url: String,
        relay_access_token: Option<Zeroizing<String>>,
        device_name: Option<String>,
    ) -> Result<SyncHydration, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::CreateAccount {
                relay_url,
                relay_access_token,
                device_name,
                effect_id: None,
                reply: Some(tx),
            })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn preview_join_blocking(
        &self,
        pairing_token: Zeroizing<String>,
        preview_handle: SyncSecretHandle,
    ) -> Result<SyncJoinPreview, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::PreviewJoin {
                pairing_token,
                preview_handle,
                effect_id: None,
                reply: Some(tx),
            })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn confirm_join_blocking(
        &self,
        pairing_token: Zeroizing<String>,
        mode: SyncJoinMode,
        device_name: Option<String>,
    ) -> Result<SyncHydration, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::ConfirmJoin {
                pairing_token,
                mode,
                device_name,
                effect_id: None,
                reply: Some(tx),
            })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn disconnect_blocking(&self) -> Result<SyncHydration, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::Disconnect {
                effect_id: None,
                reply: Some(tx),
            })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn rotate_sync_key_blocking(
        &self,
        retire_old_account: bool,
    ) -> Result<SyncHydration, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::RotateSyncKey {
                retire_old_account,
                effect_id: None,
                reply: Some(tx),
            })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn rotate_and_rebase_clocks_blocking(
        &self,
        retire_old_account: bool,
    ) -> Result<SyncHydration, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::RotateAndRebaseClocks {
                retire_old_account,
                effect_id: None,
                reply: Some(tx),
            })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn retry_quarantined_blocking(&self) -> Result<SyncHydration, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::RetryQuarantined {
                effect_id: None,
                reply: Some(tx),
            })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn share_local_chat_blocking(&self, chat_id: String) -> Result<SyncHydration, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::ShareLocalChat {
                chat_id,
                effect_id: None,
                reply: Some(tx),
            })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn import_rebase_buffer_blocking(&self) -> Result<SyncHydration, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::ImportRebaseBuffer {
                effect_id: None,
                reply: Some(tx),
            })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn discard_rebase_buffer_blocking(&self) -> Result<SyncHydration, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::DiscardRebaseBuffer {
                effect_id: None,
                reply: Some(tx),
            })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn export_pairing_token_blocking(&self) -> Result<Zeroizing<String>, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SyncCommand::ExportPairingToken { reply: tx })
            .map_err(|_| "sync engine stopped".to_string())?;
        rx.blocking_recv()
            .map_err(|_| "sync engine dropped reply".to_string())?
    }

    pub fn shutdown(mut self) {
        let _ = self.cmd_tx.send(SyncCommand::Shutdown);
        if let Some(handle) = self.runtime_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SyncEngine {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(SyncCommand::Shutdown);
        if let Some(handle) = self.runtime_thread.take() {
            let _ = handle.join();
        }
    }
}

// =============================================================================
// Internal Actor State Machine
// =============================================================================

struct ActiveCredentials {
    relay_url: String,
    keys: DerivedSyncKeys,
    relay_access_token: Option<Zeroizing<String>>,
    sync_epoch: i64,
}

struct SyncActor {
    config: SyncEngineConfig,
    cred_store: Arc<dyn SyncCredentialStore>,
    transport: Arc<dyn SyncTransport>,
    on_event: Arc<dyn Fn(SyncEvent) + Send + Sync + 'static>,
    state: SyncConnectionState,
    high_water_warning: bool,
    clock_skew_notice: Option<String>,
    status_detail: Option<String>,
    startup_catchup_pending: bool,
    active: Option<ActiveCredentials>,
    ws_rx: Option<mpsc::UnboundedReceiver<WsEvent>>,
    paused_for_fatal: bool,
}

impl SyncActor {
    fn new(
        config: SyncEngineConfig,
        cred_store: Arc<dyn SyncCredentialStore>,
        transport: Arc<dyn SyncTransport>,
        on_event: Arc<dyn Fn(SyncEvent) + Send + Sync + 'static>,
        startup_catchup_pending: bool,
    ) -> Self {
        Self {
            config,
            cred_store,
            transport,
            on_event,
            state: SyncConnectionState::NotConfigured,
            high_water_warning: false,
            clock_skew_notice: None,
            status_detail: None,
            startup_catchup_pending,
            active: None,
            ws_rx: None,
            paused_for_fatal: false,
        }
    }

    fn registry(&self) -> &AppRegistry {
        match self.config.registry {
            Some(ref r) => r.as_ref(),
            None => default_registry(),
        }
    }

    fn open_db(&self) -> Result<Connection, String> {
        open_sync_rw(&self.config.db_path).map_err(|e| e.to_string())
    }

    async fn run(&mut self, mut cmd_rx: mpsc::UnboundedReceiver<SyncCommand>) {
        // Load persisted account credentials on startup.
        self.load_active_credentials_from_disk();
        if self.active.is_some() {
            // Replay any deferred ops after schema version upgrades first.
            if let Ok(conn) = self.open_db()
                && let Some(ref act) = self.active
            {
                let _ = replay_deferred_ops(
                    &conn,
                    self.registry(),
                    &act.keys.account_id,
                    Utc::now().timestamp_millis(),
                );
            }
            if self.config.enable_background_ws {
                let _ = self.run_sync_cycle(true).await;
                self.reconnect_ws_if_needed().await;
            }
        }
        self.emit_hydration();

        let mut poll_tick = tokio::time::interval(Duration::from_secs(30));
        poll_tick.tick().await;

        loop {
            tokio::select! {
                maybe_cmd = cmd_rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    if matches!(cmd, SyncCommand::Shutdown) {
                        self.ws_rx = None;
                        break;
                    }
                    self.handle_command(cmd).await;
                }
                ws_ev = async {
                    match self.ws_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match ws_ev {
                        Some(WsEvent::HeadAdvanced { .. }) | Some(WsEvent::ResetRequired { .. }) => {
                            if !self.paused_for_fatal {
                                let _ = self.run_sync_cycle(false).await;
                                self.emit_hydration();
                            }
                        }
                        Some(WsEvent::Disconnected(_)) | None => {
                            self.ws_rx = None;
                        }
                    }
                }
                _ = poll_tick.tick() => {
                    if self.config.enable_background_ws && self.active.is_some() && !self.paused_for_fatal {
                        let _ = self.run_sync_cycle(false).await;
                        if self.ws_rx.is_none() && !self.paused_for_fatal {
                            self.reconnect_ws_if_needed().await;
                        }
                        self.emit_hydration();
                    }
                }
            }
        }
    }

    fn load_active_credentials_from_disk(&mut self) {
        let Ok(conn) = self.open_db() else {
            return;
        };
        let Ok(self_row) = load_sync_self(&conn) else {
            return;
        };
        if self_row.account_id.is_empty() || self_row.relay_url.is_empty() {
            let _ = self.cred_store.clear_staged_bundle();
            self.active = None;
            self.state = SyncConnectionState::NotConfigured;
            self.paused_for_fatal = false;
            return;
        }
        // Two-phase Keychain + SQLite crash recovery:
        // Always resolve via `resolve_bundle_for_account` so any unpromoted/partially-promoted
        // complete staged bundle (`KEY_SYNC_STAGED_BUNDLE`) for `self_row.account_id` takes
        // precedence over a potentially half-promoted live slot (master updated, relay token
        // stale) and fails closed on staged read errors!
        match self
            .cred_store
            .resolve_bundle_for_account(&self_row.account_id, &self_row.device_id)
        {
            Ok(ResolvedAccountBundle::Matched(bundle)) => {
                let keys = bundle.master_key.derive_keys();
                self.active = Some(ActiveCredentials {
                    relay_url: self_row.relay_url,
                    keys,
                    relay_access_token: bundle.relay_access_token,
                    sync_epoch: self_row.sync_epoch,
                });
                self.state = SyncConnectionState::Connecting;
                self.paused_for_fatal = false;
            }
            Ok(ResolvedAccountBundle::WrongKey) => {
                self.active = None;
                self.state = SyncConnectionState::WrongSyncKey;
                self.paused_for_fatal = true;
            }
            Ok(ResolvedAccountBundle::Missing) => {
                self.active = None;
                self.state = SyncConnectionState::AuthError(
                    "Sync key missing from OS Keychain/Keystore; re-pair device".into(),
                );
                self.paused_for_fatal = true;
            }
            Err(GetSecretResult::KeyInvalidated(reason)) => {
                self.active = None;
                self.state = SyncConnectionState::AuthError(format!(
                    "Keystore invalidated ({reason}); re-pair device"
                ));
                self.paused_for_fatal = true;
            }
            Err(other) => {
                self.active = None;
                self.state = SyncConnectionState::Error(format!("Credential error: {other:?}"));
                self.paused_for_fatal = true;
            }
        }
    }

    async fn handle_command(&mut self, cmd: SyncCommand) {
        match cmd {
            SyncCommand::SyncNow { reply } => {
                let res = if self.active.is_some() {
                    self.paused_for_fatal = false;
                    let r = self.run_sync_cycle(true).await;
                    if self.config.enable_background_ws && !self.paused_for_fatal {
                        self.reconnect_ws_if_needed().await;
                    }
                    let h = self.build_hydration();
                    (self.on_event)(SyncEvent::Hydrated(Box::new(h.clone())));
                    r.map(|()| h)
                } else {
                    let h = self.build_hydration();
                    (self.on_event)(SyncEvent::Hydrated(Box::new(h.clone())));
                    Ok(h)
                };
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::CreateAccount {
                relay_url,
                relay_access_token,
                device_name,
                effect_id,
                reply,
            } => {
                let res = self
                    .cmd_create_account(&relay_url, relay_access_token, device_name)
                    .await;
                self.finish_effect(effect_id, &res, "Sync account created");
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::PreviewJoin {
                pairing_token,
                preview_handle,
                effect_id,
                reply,
            } => {
                let res = self
                    .cmd_preview_join(&pairing_token, preview_handle)
                    .await;
                match &res {
                    Ok(preview) => {
                        (self.on_event)(SyncEvent::JoinPreviewReady {
                            preview: preview.clone(),
                            effect_id,
                        });
                        if let Some(eid) = effect_id {
                            (self.on_event)(SyncEvent::EffectOutcome {
                                effect_id: eid,
                                ok: true,
                                detail: format!("Verified account {}", preview.account_fingerprint),
                            });
                        }
                    }
                    Err(err) => {
                        if let Some(eid) = effect_id {
                            (self.on_event)(SyncEvent::EffectOutcome {
                                effect_id: eid,
                                ok: false,
                                detail: err.clone(),
                            });
                        }
                    }
                }
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::ConfirmJoin {
                pairing_token,
                mode,
                device_name,
                effect_id,
                reply,
            } => {
                let res = self.cmd_confirm_join(&pairing_token, mode, device_name).await;
                self.finish_effect(effect_id, &res, "Joined sync account");
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::Disconnect { effect_id, reply } => {
                let res = self.cmd_disconnect();
                self.finish_effect(effect_id, &res, "Disconnected from sync account");
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::SaveDeviceName {
                name,
                effect_id,
                reply,
            } => {
                let res = self.cmd_save_device_name(&name).await;
                self.finish_effect(effect_id, &res, "Updated device name");
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::RotateSyncKey {
                retire_old_account,
                effect_id,
                reply,
            } => {
                let res = self.cmd_rotate_sync_key(retire_old_account, false).await;
                self.finish_effect(effect_id, &res, "Rotated sync key");
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::RotateAndRebaseClocks {
                retire_old_account,
                effect_id,
                reply,
            } => {
                let res = self.cmd_rotate_sync_key(retire_old_account, true).await;
                self.finish_effect(effect_id, &res, "Rotated sync key and rebased clocks");
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::RetryQuarantined { effect_id, reply } => {
                let res = self.cmd_retry_quarantined().await;
                self.finish_effect(effect_id, &res, "Retried quarantined batches");
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::ShareLocalChat {
                chat_id,
                effect_id,
                reply,
            } => {
                let res = self.cmd_share_local_chat(&chat_id).await;
                self.finish_effect(effect_id, &res, "Shared local chat to synced account");
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::ImportRebaseBuffer { effect_id, reply } => {
                let res = self.cmd_import_rebase_buffer().await;
                self.finish_effect(
                    effect_id,
                    &res,
                    "Imported pre-rebase local edits with fresh clocks",
                );
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::DiscardRebaseBuffer { effect_id, reply } => {
                let res = self.cmd_discard_rebase_buffer();
                self.finish_effect(effect_id, &res, "Discarded pre-rebase local edits");
                if let Some(tx) = reply {
                    let _ = tx.send(res);
                }
            }
            SyncCommand::ExportPairingToken { reply } => {
                let res = self.cmd_export_pairing_token();
                let _ = reply.send(res);
            }
            SyncCommand::Shutdown => {}
        }
    }

    fn finish_effect(
        &self,
        effect_id: Option<u64>,
        res: &Result<SyncHydration, String>,
        ok_msg: &str,
    ) {
        let h = match res {
            Ok(h) => h.clone(),
            Err(_) => self.build_hydration(),
        };
        (self.on_event)(SyncEvent::Hydrated(Box::new(h)));
        if let Some(eid) = effect_id {
            match res {
                Ok(_) => (self.on_event)(SyncEvent::EffectOutcome {
                    effect_id: eid,
                    ok: true,
                    detail: ok_msg.to_string(),
                }),
                Err(e) => (self.on_event)(SyncEvent::EffectOutcome {
                    effect_id: eid,
                    ok: false,
                    detail: e.clone(),
                }),
            }
        }
    }

    async fn reconnect_ws_if_needed(&mut self) {
        self.ws_rx = None;
        let Some(ref act) = self.active else {
            return;
        };
        let Ok(conn) = self.open_db() else {
            return;
        };
        let Ok(self_row) = load_sync_self(&conn) else {
            return;
        };
        if let Ok(rx) = self
            .transport
            .connect_ws(
                &act.relay_url,
                &act.keys.account_id,
                &act.keys.auth_token,
                act.relay_access_token.as_deref().map(String::as_str),
                &self_row.device_id,
                self_row.received_server_seq,
                &self_row.last_server_batch_id,
            )
            .await
        {
            self.ws_rx = Some(rx);
        }
    }

    // -------------------------------------------------------------------------
    // Account Lifecycle Commands
    // -------------------------------------------------------------------------

    async fn cmd_create_account(
        &mut self,
        relay_url: &str,
        relay_access_token: Option<Zeroizing<String>>,
        device_name: Option<String>,
    ) -> Result<SyncHydration, String> {
        let normalized_url = validate_relay_url(relay_url).map_err(|e| e.to_string())?;
        let master_key = SyncMasterKey::generate().map_err(|e| e.to_string())?;
        let keys = master_key.derive_keys();

        // 0. Ensure any earlier unpromoted committed credentials are finalized in live Keychain
        //    BEFORE mutating relay or overwriting the staged slot!
        let (prev_committed_account_id, device_id) = {
            let conn = self.open_db()?;
            let sr = load_sync_self(&conn).map_err(|e| e.to_string())?;
            (sr.account_id, sr.device_id)
        };
        self.cred_store
            .ensure_committed_bundle_promoted(&prev_committed_account_id, &device_id)?;

        // 1. Upload immutable keycheck sentinel BEFORE persisting locally so failed relay
        //    setup never leaves partial broken credentials behind.
        let kc_bytes = encrypt_keycheck(&keys.enc_key, &keys.account_id, &KeycheckSentinel::standard())
            .map_err(|e| e.to_string())?;
        let kc_sha = sha256_bytes(&kc_bytes);
        self.transport
            .put_keycheck(
                &normalized_url,
                &keys.account_id,
                &keys.auth_token,
                &keys.admin_token,
                relay_access_token.as_deref().map(String::as_str),
                kc_bytes,
            )
            .await
            .map_err(|e| e.to_string())?;

        // 2. Two-phase crash-atomic Keychain staging BEFORE mutating SQLite!
        self.cred_store.stage_bundle_verified(
            &prev_committed_account_id,
            &master_key,
            relay_access_token.as_deref().map(String::as_str),
            &device_id,
        )?;

        // 3. Cancel any previous WS and activate new account epoch in SQLite.
        self.ws_rx = None;
        self.paused_for_fatal = false;
        let now_ms = Utc::now().timestamp_millis();
        let (new_epoch, eff_name) = {
            let conn = self.open_db()?;
            let db_res = (|| -> Result<(i64, String), String> {
                let tx = begin_immediate_retry(&conn).map_err(|e| e.to_string())?;
                let prev = load_sync_self(&tx).map_err(|e| e.to_string())?;
                let next_epoch = prev.sync_epoch + 1;
                let eff_name = device_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&prev.device_name)
                    .to_string();
                tx.execute(
                    "UPDATE sync_self SET
                        device_name             = ?1,
                        sync_epoch              = ?2,
                        log_gen                 = 1,
                        received_server_seq     = 0,
                        applied_server_seq      = 0,
                        last_server_batch_id    = '',
                        account_id              = ?3,
                        last_account_id         = ?3,
                        last_synced_hlc         = 0,
                        relay_url               = ?4,
                        keycheck_sha256         = ?5,
                        backfill_done           = 0,
                        backfill_cursor         = '',
                        restore_catchup_active  = 0,
                        recovery_409_pending    = 0,
                        pending_rebase_finalize = 0,
                        pending_rebase_count    = 0,
                        pending_rebase_sha256   = NULL
                     WHERE id = 1",
                    params![
                        &eff_name,
                        next_epoch,
                        &keys.account_id,
                        &normalized_url,
                        &kc_sha[..],
                    ],
                )
                .map_err(|e| e.to_string())?;
                tx.execute("UPDATE sync_col_hlc SET synced = 0", [])
                    .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
                Ok((next_epoch, eff_name))
            })();
            match db_res {
                Ok(v) => v,
                Err(e) => {
                    let _ = self.cred_store.clear_staged_bundle();
                    return Err(e);
                }
            }
        };

        // 4. Promote staged Keychain bundle -> live slot and immediately sync `self.active` BEFORE
        //    best-effort `sync_devices` upsert so memory and SQLite NEVER diverge!
        let _ = self.cred_store.promote_staged_bundle_verified(
            &master_key,
            relay_access_token.as_deref().map(String::as_str),
            &device_id,
        );
        self.active = Some(ActiveCredentials {
            relay_url: normalized_url,
            keys,
            relay_access_token,
            sync_epoch: new_epoch,
        });
        if let Ok(conn) = self.open_db() {
            let _ = self.upsert_self_device_row(&conn, &eff_name, now_ms);
        }
        self.startup_catchup_pending = false;
        self.run_sync_cycle(true).await?;
        if self.config.enable_background_ws {
            self.reconnect_ws_if_needed().await;
        }
        Ok(self.build_hydration())
    }

    /// Read-only Step-1 Join Preview (§5.6): validates token, verifies keycheck sentinel,
    /// reads paired devices from relay into memory WITHOUT mutating local SQLite or uploading!
    async fn cmd_preview_join(
        &self,
        raw_token: &Zeroizing<String>,
        preview_handle: SyncSecretHandle,
    ) -> Result<SyncJoinPreview, String> {
        let token = PairingToken::parse(raw_token).map_err(|e| e.to_string())?;
        let keys = token.master_key.derive_keys();

        let kc_bytes = self
            .transport
            .get_keycheck(
                &token.relay_url,
                &keys.account_id,
                &keys.auth_token,
                token.relay_access_token.as_deref().map(String::as_str),
            )
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Sync account has not been initialized on relay (missing keycheck)".to_string())?;

        let sentinel = decrypt_keycheck(&keys.enc_key, &keys.account_id, &kc_bytes)
            .map_err(|_| "Wrong Sync Key: failed to decrypt relay keycheck sentinel".to_string())?;

        // Read-only scan of relay batches to discover paired devices in memory.
        let mut device_map: BTreeMap<String, (String, String, i64, bool)> = BTreeMap::new();
        let mut cursor = 0i64;
        let mut cursor_bid = String::new();
        for _ in 0..8 {
            let page = self
                .transport
                .pull(
                    &token.relay_url,
                    &keys.account_id,
                    &keys.auth_token,
                    token.relay_access_token.as_deref().map(String::as_str),
                    cursor,
                    &cursor_bid,
                    MAX_BATCHES_PER_PULL,
                    MAX_PULL_BODY_BYTES,
                )
                .await
                .map_err(|e| e.to_string())?;
            for item in &page.batches {
                if let Ok(comp) = decrypt_batch_payload(
                    &keys.enc_key,
                    &keys.account_id,
                    &item.batch_id,
                    &item.origin,
                    &item.payload,
                ) && let Ok((batch, _)) =
                    decompress_batch_bounded(&comp, MAX_BATCH_DECOMPRESSED_BYTES)
                {
                    for op in &batch.ops {
                        if let SyncOp::SetCols { tbl, row_id, cells } = op
                            && tbl == "sync_devices"
                        {
                            let entry = device_map
                                .entry(row_id.clone())
                                .or_insert_with(|| (String::new(), String::new(), 0, false));
                            for cell in cells {
                                match cell.col.as_str() {
                                    "name" => {
                                        if let Some(s) = cell.val.as_str() {
                                            entry.0 = s.to_string();
                                        }
                                    }
                                    "platform" => {
                                        if let Some(s) = cell.val.as_str() {
                                            entry.1 = s.to_string();
                                        }
                                    }
                                    "last_seen_ms" => {
                                        if let Some(ms) = cell.val.as_i64() {
                                            entry.2 = ms;
                                        }
                                    }
                                    "hidden" => {
                                        if let Some(h) = cell.val.as_i64() {
                                            entry.3 = h != 0;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            cursor = page.header.next_cursor;
            cursor_bid = page.header.next_batch_id;
            if !page.header.has_more {
                break;
            }
        }

        let local_chat_count = {
            let conn = self.open_db()?;
            if table_exists(&conn, "agent_chats").unwrap_or(false) {
                conn.query_row(
                    "SELECT COUNT(*) FROM agent_chats WHERE deleted_ms IS NULL",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(0)
                .max(0) as usize
            } else {
                0
            }
        };

        let paired_devices: Vec<SyncDeviceRecord> = device_map
            .into_iter()
            .filter(|(_, (_, _, _, hidden))| !*hidden)
            .map(|(dev_id, (name, platform, last_seen_ms, hidden))| SyncDeviceRecord {
                short_id: short_device_id(&dev_id),
                device_id: dev_id,
                name: if name.is_empty() { "Device".into() } else { name },
                platform,
                last_seen_ms,
                last_seen_label: format_relative_ms(last_seen_ms),
                is_this_device: false,
                hidden,
            })
            .collect();

        let relay_host = extract_relay_host(&token.relay_url);

        Ok(SyncJoinPreview {
            preview_token_handle: preview_handle,
            account_fingerprint: keys.account_fp.clone(),
            relay_host,
            clock_rebase: sentinel.clock_rebase,
            local_chat_count,
            paired_devices,
        })
    }

    /// Step-2 Join Activation (`UploadLocalChats` or `DownloadOnly`, plus authenticated
    /// `clock_rebase == true` baseline verification & atomic adoption!).
    async fn cmd_confirm_join(
        &mut self,
        raw_token: &Zeroizing<String>,
        mode: SyncJoinMode,
        device_name: Option<String>,
    ) -> Result<SyncHydration, String> {
        let token = PairingToken::parse(raw_token).map_err(|e| e.to_string())?;
        let keys = token.master_key.derive_keys();

        // 1. Verify relay keycheck FIRST!
        let kc_bytes = self
            .transport
            .get_keycheck(
                &token.relay_url,
                &keys.account_id,
                &keys.auth_token,
                token.relay_access_token.as_deref().map(String::as_str),
            )
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Sync account has not been initialized on relay (missing keycheck)".to_string())?;
        let kc_sha = sha256_bytes(&kc_bytes);
        let sentinel = decrypt_keycheck(&keys.enc_key, &keys.account_id, &kc_bytes)
            .map_err(|_| "Wrong Sync Key: failed to decrypt relay keycheck sentinel".to_string())?;

        // 2. If AEAD-authenticated sentinel asserts `clock_rebase == true`, pull & verify the
        //    EXACT committed baseline prefix BEFORE mutating local credentials or SQLite state (§3.6)!
        //    Post-baseline tail batches are pulled afterward via normal LWW `run_sync_cycle`.
        type VerifiedRebaseBatch = (i64, SyncBatch, [u8; 32]);
        let verified_rebase_baseline: Option<(usize, Vec<VerifiedRebaseBatch>)> =
            if sentinel.clock_rebase {
                let expected_count = sentinel.rebase_baseline_count as usize;
                let mut pulled: Vec<(i64, SyncBatch, [u8; 32])> = Vec::new();
                let mut cursor = 0i64;
                let mut cursor_bid = String::new();
                while pulled.len() < expected_count {
                    let page = self
                        .transport
                        .pull(
                            &token.relay_url,
                            &keys.account_id,
                            &keys.auth_token,
                            token.relay_access_token.as_deref().map(String::as_str),
                            cursor,
                            &cursor_bid,
                            MAX_BATCHES_PER_PULL,
                            MAX_PULL_BODY_BYTES,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    for item in page.batches {
                        if pulled.len() >= expected_count {
                            break;
                        }
                        let comp = decrypt_batch_payload(
                            &keys.enc_key,
                            &keys.account_id,
                            &item.batch_id,
                            &item.origin,
                            &item.payload,
                        )
                        .map_err(|_| "Rebase baseline batch failed AEAD verification".to_string())?;
                        let hash = sha256_bytes(&comp);
                        let (batch, _) =
                            decompress_batch_bounded(&comp, MAX_BATCH_DECOMPRESSED_BYTES)
                                .map_err(|e| format!("Rebase baseline batch invalid: {e}"))?;
                        if batch.batch_id != item.batch_id || batch.origin != item.origin {
                            return Err("Rebase baseline envelope/inner identity mismatch".into());
                        }
                        pulled.push((item.server_seq, batch, hash));
                    }
                    cursor = page.header.next_cursor;
                    cursor_bid = page.header.next_batch_id;
                    if !page.header.has_more {
                        break;
                    }
                }

                if pulled.len() < expected_count {
                    return Err(format!(
                        "Rebase baseline incomplete on relay (expected {expected_count} batches, found {})",
                        pulled.len()
                    ));
                }
                pulled.truncate(expected_count);
                let commitment_inputs: Vec<(String, [u8; 32])> = pulled
                    .iter()
                    .map(|(_, b, h)| (b.batch_id.clone(), *h))
                    .collect();
                let actual_sha = hex_encode(&compute_rebase_baseline_commitment(&commitment_inputs));
                if actual_sha != sentinel.rebase_baseline_sha256 {
                    return Err(
                        "Rebase baseline SHA-256 commitment mismatch against authenticated keycheck"
                            .into(),
                    );
                }
                Some((expected_count, pulled))
            } else {
                None
            };

        // 3. Two-phase crash-atomic Keychain staging (including device_id!) BEFORE mutating SQLite!
        //    Refuses to overwrite `KEY_SYNC_STAGED_BUNDLE` if the currently committed account still
        //    depends on an unpromoted staged bundle!
        let (prev_committed_account_id, device_id) = {
            let conn = self.open_db()?;
            let sr = load_sync_self(&conn).map_err(|e| e.to_string())?;
            (sr.account_id, sr.device_id)
        };
        self.cred_store.stage_bundle_verified(
            &prev_committed_account_id,
            &token.master_key,
            token.relay_access_token.as_deref().map(String::as_str),
            &device_id,
        )?;

        // 4. Cancel previous WS and commit account activation + Download-Only scope + rebase
        //    adoption strictly atomically inside ONE SINGLE `BEGIN IMMEDIATE` transaction (§3.6, §5.6)!
        self.ws_rx = None;
        self.paused_for_fatal = false;
        let now_ms = Utc::now().timestamp_millis();

        let (new_epoch, eff_name, rebase_report) = {
            let conn = self.open_db()?;
            let db_res = (|| -> Result<(i64, String, Option<superapp_storage::ApplyReport>), String> {
                let tx = begin_immediate_retry(&conn).map_err(|e| e.to_string())?;
                let prev = load_sync_self(&tx).map_err(|e| e.to_string())?;
                // Preserve reconnect identity across `Disconnect` (`last_account_id`) so
                // `Disconnect -> Rejoin` recognizes same-account reconnects & already-adopted
                // rebased generations cleanly!
                let prev_effective_account_id = if !prev.account_id.is_empty() {
                    prev.account_id.clone()
                } else {
                    prev.last_account_id.clone()
                };
                let same_account = !prev_effective_account_id.is_empty()
                    && prev_effective_account_id == keys.account_id;
                let already_adopted_rebase = same_account
                    && prev
                        .adopted_rebase_accounts
                        .iter()
                        .any(|a| a == &keys.account_id);
                let needs_rebase_adoption =
                    verified_rebase_baseline.is_some() && !already_adopted_rebase;
                let next_epoch = prev.sync_epoch + 1;
                let eff_name = device_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&prev.device_name)
                    .to_string();

                let rebase_report = if same_account && !needs_rebase_adoption {
                    // Same-account reconnect (including after Disconnect or rejoining an already-
                    // adopted rebased generation!): preserve local state & `sync_local_receipts`!
                    tx.execute(
                        "UPDATE sync_self SET
                            device_name             = ?1,
                            sync_epoch              = ?2,
                            account_id              = ?3,
                            last_account_id         = ?3,
                            relay_url               = ?4,
                            keycheck_sha256         = ?5,
                            recovery_409_pending    = 0,
                            pending_rebase_finalize = 0,
                            pending_rebase_count    = 0,
                            pending_rebase_sha256   = NULL
                         WHERE id = 1",
                        params![
                            &eff_name,
                            next_epoch,
                            &keys.account_id,
                            &token.relay_url,
                            &kc_sha[..],
                        ],
                    )
                    .map_err(|e| e.to_string())?;
                    if mode == SyncJoinMode::DownloadOnly {
                        activate_download_only_scope_same_account_on_tx(
                            &tx,
                            prev.last_sync_ms,
                            &prev.device_id,
                        )
                        .map_err(|e| e.to_string())?;
                    }
                    // Re-stamp intact non-excluded outbox units to `next_epoch` and atomically
                    // filter/rebuild any mixed batches or multi-part groups containing excluded
                    // chat ops so zero allowed edits are dropped and zero broken groups are emitted!
                    restamp_non_excluded_outbox_for_same_account_on_tx(
                        &tx,
                        &keys.account_id,
                        next_epoch,
                        now_ms,
                    )
                    .map_err(|e| e.to_string())?;
                    None
                } else if let Some((baseline_count, ref baseline_batches)) =
                    verified_rebase_baseline
                {
                    // Authenticated rebase join (`needs_rebase_adoption == true`): preserve
                    // `last_synced_hlc` until `adopt_verified_rebase_baseline_on_tx` completes its
                    // unsynced local diff, and handle Download-Only scoping inside adoption so
                    // private non-baseline chats stay excluded while shared baseline chats'
                    // offline edits are preserved in the recovery buffer!
                    tx.execute(
                        "UPDATE sync_self SET
                            device_name             = ?1,
                            sync_epoch              = ?2,
                            log_gen                 = 1,
                            received_server_seq     = 0,
                            applied_server_seq      = 0,
                            last_server_batch_id    = '',
                            account_id              = ?3,
                            last_account_id         = ?3,
                            relay_url               = ?4,
                            keycheck_sha256         = ?5,
                            backfill_done           = 0,
                            backfill_cursor         = '',
                            restore_catchup_active  = 0,
                            recovery_409_pending    = 0,
                            pending_rebase_finalize = 0,
                            pending_rebase_count    = 0,
                            pending_rebase_sha256   = NULL
                         WHERE id = 1",
                        params![
                            &eff_name,
                            next_epoch,
                            &keys.account_id,
                            &token.relay_url,
                            &kc_sha[..],
                        ],
                    )
                    .map_err(|e| e.to_string())?;
                    Some(
                        adopt_verified_rebase_baseline_on_tx(
                            &tx,
                            self.registry(),
                            &prev_effective_account_id,
                            &keys.account_id,
                            next_epoch,
                            baseline_batches,
                            baseline_count,
                            now_ms,
                            mode == SyncJoinMode::DownloadOnly,
                        )
                        .map_err(|e| e.to_string())?,
                    )
                } else {
                    // Fresh join to a different non-rebase account.
                    tx.execute(
                        "UPDATE sync_self SET
                            device_name             = ?1,
                            sync_epoch              = ?2,
                            log_gen                 = 1,
                            received_server_seq     = 0,
                            applied_server_seq      = 0,
                            last_server_batch_id    = '',
                            account_id              = ?3,
                            last_account_id         = ?3,
                            last_synced_hlc         = 0,
                            relay_url               = ?4,
                            keycheck_sha256         = ?5,
                            backfill_done           = 0,
                            backfill_cursor         = '',
                            restore_catchup_active  = 0,
                            recovery_409_pending    = 0,
                            pending_rebase_finalize = 0,
                            pending_rebase_count    = 0,
                            pending_rebase_sha256   = NULL
                         WHERE id = 1",
                        params![
                            &eff_name,
                            next_epoch,
                            &keys.account_id,
                            &token.relay_url,
                            &kc_sha[..],
                        ],
                    )
                    .map_err(|e| e.to_string())?;
                    if mode == SyncJoinMode::DownloadOnly {
                        activate_download_only_scope_on_tx(&tx).map_err(|e| e.to_string())?;
                    }
                    tx.execute("UPDATE sync_col_hlc SET synced = 0", [])
                        .map_err(|e| e.to_string())?;
                    None
                };

                tx.commit().map_err(|e| e.to_string())?;
                Ok((next_epoch, eff_name, rebase_report))
            })();
            match db_res {
                Ok(v) => v,
                Err(e) => {
                    // Clean up uncommitted staged key; live Keychain + SQLite remain untouched!
                    let _ = self.cred_store.clear_staged_bundle();
                    return Err(e);
                }
            }
        };

        // 5. Promote staged Keychain bundle -> live slot and immediately align `self.active`
        //    BEFORE best-effort `sync_devices` upsert so memory and SQLite NEVER diverge!
        let _ = self.cred_store.promote_staged_bundle_verified(
            &token.master_key,
            token.relay_access_token.as_deref().map(String::as_str),
            &device_id,
        );
        self.active = Some(ActiveCredentials {
            relay_url: token.relay_url.clone(),
            keys,
            relay_access_token: token.relay_access_token.clone(),
            sync_epoch: new_epoch,
        });
        if let Ok(conn) = self.open_db() {
            let _ = self.upsert_self_device_row(&conn, &eff_name, now_ms);
        }

        if let Some(report) = rebase_report
            && (!report.touched_tables.is_empty() || !report.touched_chat_ids.is_empty())
        {
            (self.on_event)(SyncEvent::RemoteApplied {
                touched_tables: report.touched_tables,
                touched_chat_ids: report.touched_chat_ids,
            });
        }
        self.startup_catchup_pending = true;

        self.run_sync_cycle(true).await?;
        if self.config.enable_background_ws && !self.paused_for_fatal {
            self.reconnect_ws_if_needed().await;
        }
        Ok(self.build_hydration())
    }

    fn cmd_disconnect(&mut self) -> Result<SyncHydration, String> {
        self.ws_rx = None;
        self.active = None;
        self.paused_for_fatal = false;
        self.startup_catchup_pending = false;
        self.clock_skew_notice = None;
        self.high_water_warning = false;
        self.status_detail = None;

        // Clear secrets from OS Keychain/Keystore first.
        self.cred_store.clear_account_secrets()?;

        // Increment `sync_epoch` and clear active account fields while PRESERVING ALL local
        // domain data, namespaced outbox rows, and `sync_local_receipts`!
        let conn = self.open_db()?;
        let tx = begin_immediate_retry(&conn).map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE sync_self SET
                sync_epoch              = sync_epoch + 1,
                account_id              = '',
                relay_url               = '',
                keycheck_sha256         = NULL,
                received_server_seq     = 0,
                applied_server_seq      = 0,
                last_server_batch_id    = '',
                backfill_done           = 0,
                backfill_cursor         = '',
                restore_catchup_active  = 0,
                recovery_409_pending    = 0,
                pending_rebase_finalize = 0,
                pending_rebase_count    = 0,
                pending_rebase_sha256   = NULL
             WHERE id = 1",
            [],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;

        self.state = SyncConnectionState::NotConfigured;
        Ok(self.build_hydration())
    }

    async fn cmd_save_device_name(&mut self, name: &str) -> Result<SyncHydration, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Device name cannot be empty".into());
        }
        let now_ms = Utc::now().timestamp_millis();
        {
            let conn = self.open_db()?;
            conn.execute(
                "UPDATE sync_self SET device_name = ?1 WHERE id = 1",
                params![trimmed],
            )
            .map_err(|e| e.to_string())?;
            self.upsert_self_device_row(&conn, trimmed, now_ms)?;
        }
        if self.active.is_some() && !self.paused_for_fatal {
            let _ = self.run_sync_cycle(false).await;
        }
        Ok(self.build_hydration())
    }

    async fn cmd_rotate_sync_key(
        &mut self,
        retire_old_account: bool,
        rebase_clocks: bool,
    ) -> Result<SyncHydration, String> {
        let old = self
            .active
            .as_ref()
            .ok_or_else(|| "Sync is not configured".to_string())?;
        let relay_url = old.relay_url.clone();
        let relay_access_token = old.relay_access_token.clone();
        let old_account_id = old.keys.account_id.clone();
        let old_auth_token = old.keys.auth_token.clone();
        let old_admin_token = old.keys.admin_token.clone();
        let old_sync_epoch = old.sync_epoch;

        // Before staging a clock rebase, pull and apply ALL remote batches already on the old
        // account (plus any staged/deferred ops) so peers' already-pushed history is included in
        // the authoritative baseline!
        if rebase_clocks {
            {
                let conn = self.open_db()?;
                let sr = load_sync_self(&conn).map_err(|e| e.to_string())?;
                let _ = replay_complete_staged_groups(
                    &conn,
                    self.registry(),
                    &old_account_id,
                    old_sync_epoch,
                    sr.log_gen,
                    Utc::now().timestamp_millis(),
                );
            }
            if let Err(err) = self.pull_all_pages(None).await
                && !matches!(err, RelayError::AccountRetired)
            {
                return Err(format!(
                    "Cannot rebase clocks before catching up with current sync account: {err}"
                ));
            }
            if self.paused_for_fatal {
                return Err(
                    "Sync is paused due to a keycheck/auth error; resolve before rebasing clocks"
                        .into(),
                );
            }
            if let Ok(conn) = self.open_db() {
                let _ = replay_deferred_ops(
                    &conn,
                    self.registry(),
                    &old_account_id,
                    Utc::now().timestamp_millis(),
                );
            }
        }

        let device_id = {
            let conn = self.open_db()?;
            load_sync_self(&conn).map_err(|e| e.to_string())?.device_id
        };
        // Ensure any earlier unpromoted committed credentials are finalized in live Keychain
        // BEFORE enqueuing retirement or overwriting the staged slot!
        self.cred_store
            .ensure_committed_bundle_promoted(&old_account_id, &device_id)?;

        let new_master_key = SyncMasterKey::generate().map_err(|e| e.to_string())?;
        let new_keys = new_master_key.derive_keys();
        let now_ms = Utc::now().timestamp_millis();

        // Cancel existing WS immediately before epoch bump.
        self.ws_rx = None;

        // Persist successor-guarded pending retirement in Keychain/Keystore BEFORE switch.
        // `attempt_pending_retirement` strictly requires `sync_self.account_id == successor_account_id`
        // AND `backfill_done && outbox == 0 && !pending_rebase_finalize`, so a crash prior to
        // switch can NEVER retire the still-live old account!
        let mut wrote_pending_retire = false;
        if retire_old_account {
            let pending = PendingRetireAccount {
                relay_url: relay_url.clone(),
                account_id: old_account_id.clone(),
                successor_account_id: new_keys.account_id.clone(),
                auth_token: old_auth_token.to_string(),
                admin_token: old_admin_token.to_string(),
                relay_access_token: relay_access_token.as_ref().map(|t| t.to_string()),
            };
            self.cred_store.enqueue_pending_retire_verified(pending)?;
            wrote_pending_retire = true;
        }

        if rebase_clocks {
            // §3.6 Two-phase crash-atomic & resumable `Rotate & Rebase Clocks`:
            // 1. Stage new credentials into `KEY_SYNC_STAGED_BUNDLE` WITHOUT overwriting live
            //    `KEY_SYNC_MASTER_KEY` (zero `WrongSyncKey` crash window!).
            if let Err(err) = self.cred_store.stage_bundle_verified(
                &old_account_id,
                &new_master_key,
                relay_access_token.as_deref().map(String::as_str),
                &device_id,
            ) {
                if wrote_pending_retire {
                    let _ = self.cred_store.remove_pending_retire_for(&old_account_id);
                }
                return Err(err);
            }

            // 2. Atomically rebase local clocks + switch `sync_self` + enqueue complete baseline
            //    outbox + persist `(pending_rebase_finalize=1, count, sha256)` in ONE transaction!
            let staged = {
                let conn = self.open_db()?;
                match rebase_local_clocks_and_stage_account(
                    &conn,
                    self.registry(),
                    &new_keys.account_id,
                    now_ms,
                ) {
                    Ok(s) => s,
                    Err(db_err) => {
                        let _ = self.cred_store.clear_staged_bundle();
                        if wrote_pending_retire {
                            let _ = self.cred_store.remove_pending_retire_for(&old_account_id);
                        }
                        return Err(db_err.to_string());
                    }
                }
            };

            // 3. Promote staged Keychain bundle -> live slot and align `self.active`.
            let _ = self.cred_store.promote_staged_bundle_verified(
                &new_master_key,
                relay_access_token.as_deref().map(String::as_str),
                &device_id,
            );
            self.active = Some(ActiveCredentials {
                relay_url: relay_url.clone(),
                keys: new_keys.clone(),
                relay_access_token: relay_access_token.clone(),
                sync_epoch: staged.sync_epoch,
            });
            self.paused_for_fatal = false;

            // 4. Push baseline batches and seal `PUT /keycheck` (resumable across crashes/offline!).
            if let Err(err) = self.finalize_pending_rebase().await {
                let msg = err.to_string();
                let _ = self.handle_sync_error(err);
                return Err(msg);
            }
        } else {
            // Ordinary `Rotate Sync Key` (§3.6): preserve per-cell (hlc, writer_origin).
            let kc_bytes = encrypt_keycheck(
                &new_keys.enc_key,
                &new_keys.account_id,
                &KeycheckSentinel::standard(),
            )
            .map_err(|e| e.to_string())?;
            let kc_sha = sha256_bytes(&kc_bytes);
            if let Err(e) = self
                .transport
                .put_keycheck(
                    &relay_url,
                    &new_keys.account_id,
                    &new_keys.auth_token,
                    &new_keys.admin_token,
                    relay_access_token.as_deref().map(String::as_str),
                    kc_bytes,
                )
                .await
            {
                if wrote_pending_retire {
                    let _ = self.cred_store.remove_pending_retire_for(&old_account_id);
                }
                return Err(e.to_string());
            }

            // Stage new credentials WITHOUT overwriting live `KEY_SYNC_MASTER_KEY` before SQLite commit!
            if let Err(e) = self.cred_store.stage_bundle_verified(
                &old_account_id,
                &new_master_key,
                relay_access_token.as_deref().map(String::as_str),
                &device_id,
            ) {
                if wrote_pending_retire {
                    let _ = self.cred_store.remove_pending_retire_for(&old_account_id);
                }
                return Err(e);
            }

            let new_epoch = {
                let conn = self.open_db()?;
                let db_res = (|| -> Result<i64, String> {
                    let tx = begin_immediate_retry(&conn).map_err(|e| e.to_string())?;
                    let prev = load_sync_self(&tx).map_err(|e| e.to_string())?;
                    let next_epoch = prev.sync_epoch + 1;
                    tx.execute(
                        "UPDATE sync_self SET
                            sync_epoch              = ?1,
                            log_gen                 = 1,
                            received_server_seq     = 0,
                            applied_server_seq      = 0,
                            last_server_batch_id    = '',
                            account_id              = ?2,
                            last_account_id         = ?2,
                            last_synced_hlc         = 0,
                            keycheck_sha256         = ?3,
                            backfill_done           = 0,
                            backfill_cursor         = '',
                            restore_catchup_active  = 0,
                            recovery_409_pending    = 0,
                            pending_rebase_finalize = 0,
                            pending_rebase_count    = 0,
                            pending_rebase_sha256   = NULL
                         WHERE id = 1",
                        params![next_epoch, &new_keys.account_id, &kc_sha[..]],
                    )
                    .map_err(|e| e.to_string())?;
                    tx.execute("UPDATE sync_col_hlc SET synced = 0", [])
                        .map_err(|e| e.to_string())?;
                    tx.commit().map_err(|e| e.to_string())?;
                    Ok(next_epoch)
                })();
                match db_res {
                    Ok(ep) => ep,
                    Err(e) => {
                        let _ = self.cred_store.clear_staged_bundle();
                        if wrote_pending_retire {
                            let _ = self.cred_store.remove_pending_retire_for(&old_account_id);
                        }
                        return Err(e);
                    }
                }
            };
            let _ = self.cred_store.promote_staged_bundle_verified(
                &new_master_key,
                relay_access_token.as_deref().map(String::as_str),
                &device_id,
            );
            self.active = Some(ActiveCredentials {
                relay_url: relay_url.clone(),
                keys: new_keys,
                relay_access_token: relay_access_token.clone(),
                sync_epoch: new_epoch,
            });
            self.paused_for_fatal = false;
            self.run_sync_cycle(true).await?;
        }

        // Attempt durable retirement of the old DO (strictly gated on successor activation +
        // backfill_done + empty outbox + !pending_rebase_finalize!).
        let retire_warning = self.attempt_pending_retirement().await.err();

        if self.config.enable_background_ws && !self.paused_for_fatal {
            self.reconnect_ws_if_needed().await;
        }
        if !self.paused_for_fatal {
            self.state = SyncConnectionState::Synced;
            if let Some(warn) = retire_warning {
                self.status_detail = Some(format!(
                    "Rotated to new sync key, but retiring the old relay account failed ({warn}); will retry automatically."
                ));
            } else if self.cred_store.load_pending_retire().is_none() {
                self.status_detail = None;
            }
        }
        Ok(self.build_hydration())
    }

    /// Resumable completion of a durably staged `Rotate & Rebase Clocks` operation (§3.6):
    /// pushes all committed baseline outbox batches FIRST, verifies zero dead-letters, zero
    /// remaining baseline outbox rows, AND receipt commitment parity, then seals `PUT /keycheck`
    /// with `(pending_rebase_count, pending_rebase_sha256)` (idempotently verifying on 409).
    async fn finalize_pending_rebase(&mut self) -> Result<(), RelayError> {
        let Some(ref act) = self.active else {
            return Ok(());
        };
        let relay_url = act.relay_url.clone();
        let account_id = act.keys.account_id.clone();
        let auth_token = act.keys.auth_token.clone();
        let admin_token = act.keys.admin_token.clone();
        let enc_key = *act.keys.enc_key;
        let relay_token = act.relay_access_token.clone();
        let sync_epoch = act.sync_epoch;

        let (expected_count, expected_sha) = {
            let conn = self.open_db().map_err(RelayError::Network)?;
            let self_row = load_sync_self(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
            if !self_row.pending_rebase_finalize || self_row.account_id != account_id {
                return Ok(());
            }
            let sha_vec = self_row.pending_rebase_sha256.ok_or_else(|| {
                RelayError::PermanentClientError {
                    status: 400,
                    message: "Missing persisted rebase commitment hash".into(),
                }
            })?;
            if sha_vec.len() != 32 {
                return Err(RelayError::PermanentClientError {
                    status: 400,
                    message: "Corrupt persisted rebase commitment hash".into(),
                });
            }
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&sha_vec);
            (self_row.pending_rebase_count.max(0) as u64, arr)
        };

        // 1. Push all staged baseline batches to the new DO FIRST (ignoring backoff)!
        self.push_pending_outbox(true).await?;

        // 2. Verify zero baseline dead-letters, zero remaining pending outbox rows, AND exact
        //    receipt prefix SHA-256 parity BEFORE sealing `PUT /keycheck`!
        {
            let conn = self.open_db().map_err(RelayError::Network)?;
            let dead_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sync_local_dead_letter WHERE account_id = ?1",
                    params![&account_id],
                    |r| r.get(0),
                )
                .map_err(|e| RelayError::Network(e.to_string()))?;
            if dead_count > 0 {
                let msg = format!(
                    "Clock rebase baseline upload failed ({dead_count} dead-lettered batch(es)); keycheck was NOT sealed. Disconnect to reset or re-pair."
                );
                self.paused_for_fatal = true;
                self.ws_rx = None;
                self.state = SyncConnectionState::Error(msg.clone());
                self.status_detail = Some(msg.clone());
                return Err(RelayError::PermanentClientError {
                    status: 400,
                    message: msg,
                });
            }
            let pending_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sync_outbox WHERE account_id = ?1 AND sync_epoch = ?2",
                    params![&account_id, sync_epoch],
                    |r| r.get(0),
                )
                .map_err(|e| RelayError::Network(e.to_string()))?;
            if pending_count > 0 {
                return Err(RelayError::Network(format!(
                    "Rebase baseline upload incomplete ({pending_count} batches remaining); will retry automatically"
                )));
            }
            let mut stmt = conn
                .prepare(
                    "SELECT batch_id, canonical_sha256 FROM sync_local_receipts
                     WHERE account_id = ?1
                     ORDER BY rowid ASC
                     LIMIT ?2",
                )
                .map_err(|e| RelayError::Network(e.to_string()))?;
            let receipts: Vec<(String, [u8; 32])> = stmt
                .query_map(params![&account_id, expected_count as i64], |r| {
                    let bid: String = r.get(0)?;
                    let sha: Vec<u8> = r.get(1)?;
                    Ok((bid, sha))
                })
                .map_err(|e| RelayError::Network(e.to_string()))?
                .filter_map(Result::ok)
                .filter_map(|(bid, sha)| {
                    if sha.len() == 32 {
                        let mut arr = [0u8; 32];
                        arr.copy_from_slice(&sha);
                        Some((bid, arr))
                    } else {
                        None
                    }
                })
                .collect();
            if receipts.len() as u64 != expected_count
                || compute_rebase_baseline_commitment(&receipts) != expected_sha
            {
                let msg = "Rebase baseline receipt commitment mismatch; refusing to seal keycheck. Disconnect to reset."
                    .to_string();
                self.paused_for_fatal = true;
                self.ws_rx = None;
                self.state = SyncConnectionState::Error(msg.clone());
                self.status_detail = Some(msg.clone());
                return Err(RelayError::PermanentClientError {
                    status: 400,
                    message: msg,
                });
            }
        }

        // 3. Seal AEAD-authenticated rebase commitment into immutable `PUT /keycheck`!
        let sentinel = KeycheckSentinel::clock_rebase(expected_count, expected_sha);
        let kc_bytes = encrypt_keycheck(&enc_key, &account_id, &sentinel)
            .map_err(|e| RelayError::WireFormat(e.to_string()))?;
        let mut pinned_sha = sha256_bytes(&kc_bytes);

        match self
            .transport
            .put_keycheck(
                &relay_url,
                &account_id,
                &auth_token,
                &admin_token,
                relay_token.as_deref().map(String::as_str),
                kc_bytes,
            )
            .await
        {
            Ok(()) => {}
            Err(RelayError::KeycheckConflict(detail)) => {
                // Idempotent crash recovery: if a previous attempt succeeded on relay right before
                // crash, GET /keycheck and verify the exact persisted commitment matches!
                let remote_kc = self
                    .transport
                    .get_keycheck(
                        &relay_url,
                        &account_id,
                        &auth_token,
                        relay_token.as_deref().map(String::as_str),
                    )
                    .await?
                    .ok_or_else(|| RelayError::KeycheckConflict(detail.clone()))?;
                let remote_sentinel = decrypt_keycheck(&enc_key, &account_id, &remote_kc)
                    .map_err(|_| RelayError::KeycheckConflict(detail.clone()))?;
                let expected_hex = hex_encode(&expected_sha);
                if remote_sentinel.clock_rebase
                    && remote_sentinel.rebase_baseline_count == expected_count
                    && remote_sentinel.rebase_baseline_sha256 == expected_hex
                {
                    pinned_sha = sha256_bytes(&remote_kc);
                } else {
                    return Err(RelayError::KeycheckConflict(detail));
                }
            }
            Err(other) => return Err(other),
        }

        // 4. Persist pinned `keycheck_sha256`, record this rebased generation as adopted (so
        //    reconnecting to it after Disconnect never rolls back post-baseline edits!), and clear
        //    `pending_rebase_finalize = 0` atomically.
        let conn = self.open_db().map_err(RelayError::Network)?;
        let tx = begin_immediate_retry(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
        tx.execute(
            "UPDATE sync_self SET
                keycheck_sha256         = ?1,
                pending_rebase_finalize = 0,
                pending_rebase_count    = 0,
                pending_rebase_sha256   = NULL
             WHERE id = 1",
            params![&pinned_sha[..]],
        )
        .map_err(|e| RelayError::Network(e.to_string()))?;
        record_adopted_rebase_account_on_tx(&tx, &account_id)
            .map_err(|e| RelayError::Network(e.to_string()))?;
        tx.commit()
            .map_err(|e| RelayError::Network(e.to_string()))?;
        Ok(())
    }

    /// Retries all persisted old-account `DELETE` retirements queued in OS Keychain/Keystore.
    /// - Strictly guarded against self-retirement on pre-switch crash (`account_id == active` ->
    ///   dropped without ever deleting our live account!).
    /// - Gated on proven baseline completion on the successor account (`backfill_done &&
    ///   pending_outbox == 0 && dead_letters == 0 && !pending_rebase_finalize &&
    ///   !recovery_409_pending && keycheck_sha256.is_some() && !paused_for_fatal`) so a failed /
    ///   dead-lettered ordinary rotation can NEVER retire the old account prematurely!
    /// - Supports multiple queued retirements across consecutive rotations without overwriting!
    async fn attempt_pending_retirement(&mut self) -> Result<(), String> {
        let queue = self.cred_store.load_pending_retires();
        if queue.is_empty() {
            return Ok(());
        }
        let (cur_account_id, cur_ready_for_retire, dead_letters) = {
            let conn = self.open_db()?;
            let sr = load_sync_self(&conn).map_err(|e| e.to_string())?;
            let pending_outbox: i64 = if sr.account_id.is_empty() {
                0
            } else {
                conn.query_row(
                    "SELECT COUNT(*) FROM sync_outbox WHERE account_id = ?1 AND sync_epoch = ?2",
                    params![&sr.account_id, sr.sync_epoch],
                    |r| r.get(0),
                )
                .unwrap_or(1)
            };
            let dead_letters: i64 = if sr.account_id.is_empty() {
                0
            } else {
                conn.query_row(
                    "SELECT COUNT(*) FROM sync_local_dead_letter WHERE account_id = ?1",
                    params![&sr.account_id],
                    |r| r.get(0),
                )
                .unwrap_or(1)
            };
            let ready = !sr.account_id.is_empty()
                && !self.paused_for_fatal
                && !sr.pending_rebase_finalize
                && !sr.recovery_409_pending
                && sr.keycheck_sha256.is_some()
                && sr.backfill_done
                && pending_outbox == 0
                && dead_letters == 0;
            (sr.account_id, ready, dead_letters)
        };

        let mut remaining: Vec<PendingRetireAccount> = Vec::new();
        let mut first_err: Option<String> = None;

        for pending in queue {
            // Guard 1: Crash happened BEFORE SQLite switched away from `pending.account_id` ->
            // NEVER retire our still-live account; drop the stale pre-switch entry!
            if pending.account_id == cur_account_id {
                continue;
            }
            // Guard 2: If `cur_account_id` is not active yet or is still finishing backfill/rebase
            // (or has dead-lettered batches on the successor account!), keep queued until ready!
            if cur_account_id.is_empty() {
                remaining.push(pending);
                continue;
            }
            if !cur_ready_for_retire {
                if dead_letters > 0 && first_err.is_none() {
                    first_err = Some(format!(
                        "{dead_letters} dead-lettered batch(es) on the new account prevented baseline completion"
                    ));
                }
                remaining.push(pending);
                continue;
            }

            match self
                .transport
                .delete_account(
                    &pending.relay_url,
                    &pending.account_id,
                    &pending.auth_token,
                    &pending.admin_token,
                    pending.relay_access_token.as_deref(),
                )
                .await
            {
                Ok(()) | Err(RelayError::AccountRetired) => {}
                Err(RelayError::PermanentClientError {
                    status: 404,
                    ref message,
                }) if message.contains("account_not_initialized") => {}
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err.to_string());
                    }
                    remaining.push(pending);
                }
            }
        }

        let _ = self.cred_store.save_pending_retires_verified(&remaining);
        match first_err {
            Some(msg) => Err(msg),
            None => Ok(()),
        }
    }

    async fn cmd_retry_quarantined(&mut self) -> Result<SyncHydration, String> {
        let Some(ref act) = self.active else {
            return Err("Sync is not configured".into());
        };
        let account_id = act.keys.account_id.clone();
        let enc_key = *act.keys.enc_key;
        let sync_epoch = act.sync_epoch;
        let now_ms = Utc::now().timestamp_millis();

        let conn = self.open_db()?;
        // 1. Replay deferred ops first.
        let def_summary = replay_deferred_ops(&conn, self.registry(), &account_id, now_ms)
            .map_err(|e| e.to_string())?;
        let mut touched_tables = def_summary.touched_tables;
        let mut touched_chat_ids = def_summary.touched_chat_ids;

        // 2. Re-decrypt and re-apply quarantined batches for `account_id`.
        let q_rows: Vec<(i64, String, i64, String, Vec<u8>)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT log_gen, batch_id, server_seq, origin, ciphertext
                     FROM sync_quarantine
                     WHERE account_id = ?1
                     ORDER BY log_gen ASC, server_seq ASC",
                )
                .map_err(|e| e.to_string())?;
            stmt.query_map(params![&account_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
        };

        for (log_gen, batch_id, server_seq, origin, ct) in q_rows {
            let decoded: Result<(SyncBatch, Vec<u8>), String> =
                if ct.first() == Some(&QUARANTINE_MULTIPART_JSON_PREFIX) {
                    serde_json::from_slice::<SyncBatch>(&ct[1..])
                        .map_err(|e| e.to_string())
                        .and_then(|b| {
                            let (c, _, _) = compress_batch(&b).map_err(|e| e.to_string())?;
                            Ok((b, c))
                        })
                } else {
                    decrypt_batch_payload(&enc_key, &account_id, &batch_id, &origin, &ct)
                        .map_err(|e| e.to_string())
                        .and_then(|comp| {
                            let (b, _) =
                                decompress_batch_bounded(&comp, MAX_BATCH_DECOMPRESSED_BYTES)
                                    .map_err(|e| e.to_string())?;
                            Ok((b, comp))
                        })
                };

            if let Ok((batch, comp)) = decoded
                && let Ok(ApplyBatchOutcome::Applied(rep)) = apply_verified_batch(
                    &conn,
                    self.registry(),
                    &ApplyBatchInput {
                        account_id: &account_id,
                        sync_epoch,
                        log_gen,
                        server_seq,
                        batch: &batch,
                        compressed_bytes: &comp,
                        raw_ciphertext: &ct,
                        now_ms,
                        rebase_apply_mode: false,
                        force_apply_as_remote: false,
                        advance_cursor: false, // NEVER corrupt continuity cursor on quarantine replay!
                    },
                )
            {
                let _ = conn.execute(
                    "DELETE FROM sync_quarantine
                     WHERE account_id = ?1 AND log_gen = ?2 AND batch_id = ?3",
                    params![&account_id, log_gen, &batch_id],
                );
                touched_tables.extend(rep.touched_tables);
                touched_chat_ids.extend(rep.touched_chat_ids);
            }
        }

        if !touched_tables.is_empty() || !touched_chat_ids.is_empty() {
            (self.on_event)(SyncEvent::RemoteApplied {
                touched_tables,
                touched_chat_ids,
            });
        }
        Ok(self.build_hydration())
    }

    async fn cmd_share_local_chat(&mut self, chat_id: &str) -> Result<SyncHydration, String> {
        let now_ms = Utc::now().timestamp_millis();
        {
            let conn = self.open_db()?;
            share_local_chat_to_sync(&conn, self.registry(), chat_id, now_ms)
                .map_err(|e| e.to_string())?;
        }
        if self.active.is_some() && !self.paused_for_fatal {
            let _ = self.run_sync_cycle(false).await;
        }
        Ok(self.build_hydration())
    }

    async fn cmd_import_rebase_buffer(&mut self) -> Result<SyncHydration, String> {
        let now_ms = Utc::now().timestamp_millis();
        let report = {
            let conn = self.open_db()?;
            let (_count, rep) = import_rebase_buffer_with_fresh_clocks(&conn, self.registry(), now_ms)
                .map_err(|e| e.to_string())?;
            rep
        };
        if !report.touched_tables.is_empty() || !report.touched_chat_ids.is_empty() {
            (self.on_event)(SyncEvent::RemoteApplied {
                touched_tables: report.touched_tables,
                touched_chat_ids: report.touched_chat_ids,
            });
        }
        if self.active.is_some() && !self.paused_for_fatal {
            let _ = self.run_sync_cycle(false).await;
        }
        Ok(self.build_hydration())
    }

    fn cmd_discard_rebase_buffer(&mut self) -> Result<SyncHydration, String> {
        let conn = self.open_db()?;
        let self_row = load_sync_self(&conn).map_err(|e| e.to_string())?;
        discard_rebase_buffer(&conn, &self_row.account_id).map_err(|e| e.to_string())?;
        Ok(self.build_hydration())
    }

    fn cmd_export_pairing_token(&self) -> Result<Zeroizing<String>, String> {
        let conn = self.open_db()?;
        let self_row = load_sync_self(&conn).map_err(|e| e.to_string())?;
        if self_row.relay_url.is_empty() || self_row.account_id.is_empty() {
            return Err("Sync is not configured".into());
        }
        let bundle = match self
            .cred_store
            .resolve_bundle_for_account(&self_row.account_id, &self_row.device_id)
        {
            Ok(ResolvedAccountBundle::Matched(b)) => b,
            Ok(ResolvedAccountBundle::WrongKey) => {
                return Err(
                    "Active sync key in OS Keychain/Keystore does not match configured account"
                        .into(),
                );
            }
            Ok(ResolvedAccountBundle::Missing) => {
                return Err("Sync key not found in OS Keychain/Keystore".into());
            }
            Err(e) => return Err(format!("Failed to read sync key: {e:?}")),
        };
        let token = PairingToken {
            relay_url: self_row.relay_url,
            master_key: bundle.master_key,
            relay_access_token: bundle.relay_access_token,
        };
        token.format_zeroizing().map_err(|e| e.to_string())
    }

    fn upsert_self_device_row(
        &self,
        conn: &Connection,
        device_name: &str,
        now_ms: i64,
    ) -> Result<(), String> {
        let mut stx = SyncTx::begin(conn, now_ms).map_err(|e| e.to_string())?;
        let dev_id = stx.device_id().to_string();
        stx.conn()
            .execute(
                "INSERT INTO sync_devices (device_id, name, platform, last_seen_ms, hidden)
                 VALUES (?1, ?2, ?3, ?4, 0)
                 ON CONFLICT(device_id) DO UPDATE SET
                    name         = excluded.name,
                    platform     = excluded.platform,
                    last_seen_ms = excluded.last_seen_ms,
                    hidden       = 0",
                params![&dev_id, device_name, &self.config.platform_label, now_ms],
            )
            .map_err(|e| e.to_string())?;
        stx.record_set_cols(
            "sync_devices",
            &dev_id,
            vec![
                ("name", Value::String(device_name.to_string())),
                ("platform", Value::String(self.config.platform_label.clone())),
                ("last_seen_ms", Value::from(now_ms)),
                ("hidden", Value::from(0)),
            ],
            None,
        )
        .map_err(|e| e.to_string())?;
        stx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Core Pull -> Backfill -> Push Sync Cycle
    // -------------------------------------------------------------------------

    async fn run_sync_cycle(&mut self, drain_full_backfill: bool) -> Result<(), String> {
        if self.active.is_none() || self.paused_for_fatal {
            return Ok(());
        }
        self.state = SyncConnectionState::Syncing;

        // 0. Opportunistically finish promoting any previously unpromoted committed staged bundle,
        //    and check if a crash/offline interruption left a staged `Rotate & Rebase Clocks` incomplete!
        let (pending_rebase, pending_409, account_id, device_id, sync_epoch, log_gen) = {
            let conn = self.open_db()?;
            let sr = load_sync_self(&conn).map_err(|e| e.to_string())?;
            (
                sr.pending_rebase_finalize,
                sr.recovery_409_pending,
                sr.account_id,
                sr.device_id,
                sr.sync_epoch,
                sr.log_gen,
            )
        };
        if !account_id.is_empty() {
            let _ = self
                .cred_store
                .ensure_committed_bundle_promoted(&account_id, &device_id);
        }
        if pending_rebase {
            if let Err(err) = self.finalize_pending_rebase().await {
                return self.handle_sync_error(err);
            }
            if self.paused_for_fatal {
                self.emit_hydration();
                return Ok(());
            }
        }

        // 0b. Defensive recovery sweep for any complete multi-part groups in `sync_staging`.
        if !account_id.is_empty() {
            let conn = self.open_db()?;
            let rep = replay_complete_staged_groups(
                &conn,
                self.registry(),
                &account_id,
                sync_epoch,
                log_gen,
                Utc::now().timestamp_millis(),
            )
            .map_err(|e| e.to_string())?;
            if !rep.touched_tables.is_empty() || !rep.touched_chat_ids.is_empty() {
                (self.on_event)(SyncEvent::RemoteApplied {
                    touched_tables: rep.touched_tables,
                    touched_chat_ids: rep.touched_chat_ids,
                });
            }
        }

        // 1. Pull all available remote batches (resuming interrupted 409 deduped recovery if pending!).
        if pending_409 {
            if let Err(err) = self.recover_from_409_cursor_diverged().await {
                return self.handle_sync_error(err);
            }
        } else if let Err(err) = self.pull_all_pages(None).await {
            return self.handle_sync_error(err);
        }

        // CRITICAL (§4.3): If pull or 409 recovery paused fatally (tampered/missing keycheck or
        // wrong sync key), STOP immediately — NEVER backfill or upload pending outbox!
        if self.paused_for_fatal {
            self.emit_hydration();
            return Ok(());
        }

        // 2. Run bounded backfill chunks (1 chunk on periodic tick, full drain on explicit sync/setup).
        let now_ms = Utc::now().timestamp_millis();
        {
            let conn = self.open_db()?;
            loop {
                match backfill_next_chunk(&conn, self.registry(), now_ms, None)
                    .map_err(|e| e.to_string())?
                {
                    BackfillStep::Complete => break,
                    BackfillStep::EnqueuedChunk { .. } => {
                        if !drain_full_backfill {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                }
            }
        }

        // 3. Push queued outbox batches (with atomic multi-part group grouping + epoch fence!).
        if let Err(err) = self.push_pending_outbox(drain_full_backfill).await {
            return self.handle_sync_error(err);
        }

        // 4. Retry any persisted old-account DELETE retirement ONLY AFTER backfill & outbox push
        //    to the successor account have completed cleanly!
        let retire_warning = self.attempt_pending_retirement().await.err();

        if !self.paused_for_fatal {
            self.state = SyncConnectionState::Synced;
            if let Some(warn) = retire_warning {
                self.status_detail = Some(format!(
                    "Previous relay account retirement pending retry ({warn})."
                ));
            } else if self.cred_store.load_pending_retire().is_none() {
                self.status_detail = None;
            }
        }
        Ok(())
    }

    fn handle_sync_error(&mut self, err: RelayError) -> Result<(), String> {
        match err {
            RelayError::Network(msg) | RelayError::ServerError { message: msg, .. } => {
                // Quiet offline state — never emit Vermilion alert!
                self.state = SyncConnectionState::Offline;
                self.status_detail = Some(msg);
                Ok(())
            }
            RelayError::AccountRetired => {
                self.paused_for_fatal = true;
                self.ws_rx = None;
                self.state = SyncConnectionState::AccountRetired;
                self.status_detail = Some(
                    "Sync account was retired during key rotation. Pair with the new pairing token."
                        .into(),
                );
                Err("account_retired".into())
            }
            RelayError::StorageQuotaExceeded(msg) => {
                self.state = SyncConnectionState::QuotaExceeded;
                self.status_detail = Some(msg.clone());
                Err(msg)
            }
            RelayError::Unauthorized { message, .. } => {
                self.paused_for_fatal = true;
                self.ws_rx = None;
                self.state = SyncConnectionState::AuthError(message.clone());
                self.status_detail = Some(message.clone());
                Err(message)
            }
            RelayError::SnapshotRequired { snapshot_seq } => {
                self.paused_for_fatal = true;
                let msg = format!("Relay requires snapshot recovery (seq {snapshot_seq})");
                self.state = SyncConnectionState::Error(msg.clone());
                self.status_detail = Some(msg.clone());
                Err(msg)
            }
            other => {
                let msg = other.to_string();
                self.state = SyncConnectionState::Error(msg.clone());
                self.status_detail = Some(msg.clone());
                Err(msg)
            }
        }
    }

    async fn pull_all_pages(
        &mut self,
        mut presence_collector: Option<&mut RelayPresenceSet>,
    ) -> Result<(), RelayError> {
        let mut agg_tables = BTreeSet::new();
        let mut agg_chats = BTreeSet::new();

        loop {
            let Some(ref act) = self.active else {
                return Ok(());
            };
            let relay_url = act.relay_url.clone();
            let account_id = act.keys.account_id.clone();
            let auth_token = act.keys.auth_token.clone();
            let enc_key = *act.keys.enc_key;
            let relay_token = act.relay_access_token.clone();
            let sync_epoch = act.sync_epoch;

            let conn = self.open_db().map_err(RelayError::Network)?;
            let self_row = load_sync_self(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
            if self_row.account_id != account_id || self_row.sync_epoch != sync_epoch {
                return Ok(());
            }

            let page = match self
                .transport
                .pull(
                    &relay_url,
                    &account_id,
                    &auth_token,
                    relay_token.as_deref().map(String::as_str),
                    self_row.received_server_seq,
                    &self_row.last_server_batch_id,
                    MAX_BATCHES_PER_PULL,
                    MAX_PULL_BODY_BYTES,
                )
                .await
            {
                Ok(p) => p,
                Err(RelayError::CursorDiverged { .. }) if presence_collector.is_none() => {
                    // 409 Continuity Recovery (§4.3)!
                    return self.recover_from_409_cursor_diverged().await;
                }
                Err(e) => return Err(e),
            };

            self.high_water_warning = page.header.high_water;
            let now_ms = Utc::now().timestamp_millis();

            for item in &page.batches {
                // Re-read sync_self in case device identity rotated mid-page!
                let cur_self =
                    load_sync_self(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
                if cur_self.account_id != account_id || cur_self.sync_epoch != sync_epoch {
                    return Ok(());
                }

                // 1. Always AEAD-decrypt first!
                let compressed = match decrypt_batch_payload(
                    &enc_key,
                    &account_id,
                    &item.batch_id,
                    &item.origin,
                    &item.payload,
                ) {
                    Ok(pt) => pt,
                    Err(_) => {
                        // Pinned keycheck disambiguation (§3.2)!
                        self.handle_aead_failure_on_batch(
                            &conn,
                            &cur_self,
                            &relay_url,
                            &account_id,
                            &auth_token,
                            &enc_key,
                            relay_token.as_deref().map(String::as_str),
                            item.server_seq,
                            &item.batch_id,
                            &item.origin,
                            &item.payload,
                            now_ms,
                        )
                        .await?;
                        if self.paused_for_fatal {
                            return Ok(());
                        }
                        continue;
                    }
                };

                // 2. Bounded deflate decompression + inner identity verification.
                let batch = match decompress_batch_bounded(&compressed, MAX_BATCH_DECOMPRESSED_BYTES)
                {
                    Ok((b, _))
                        if b.batch_id == item.batch_id && b.origin == item.origin =>
                    {
                        b
                    }
                    Ok(_) => {
                        self.quarantine_protocol_error(
                            &conn,
                            &account_id,
                            cur_self.log_gen,
                            item.server_seq,
                            &item.batch_id,
                            &item.origin,
                            &item.payload,
                            "inner SyncBatch batch_id/origin mismatch against wire envelope",
                            now_ms,
                        )?;
                        continue;
                    }
                    Err(e) => {
                        self.quarantine_protocol_error(
                            &conn,
                            &account_id,
                            cur_self.log_gen,
                            item.server_seq,
                            &item.batch_id,
                            &item.origin,
                            &item.payload,
                            &e.to_string(),
                            now_ms,
                        )?;
                        continue;
                    }
                };

                if let Some(ref mut pres) = presence_collector {
                    pres.record_batch(&batch);
                }

                // 3. Apply batch atomically (handling deterministic single-side clone resolution!).
                let outcome = apply_verified_batch(
                    &conn,
                    self.registry(),
                    &ApplyBatchInput {
                        account_id: &account_id,
                        sync_epoch,
                        log_gen: cur_self.log_gen,
                        server_seq: item.server_seq,
                        batch: &batch,
                        compressed_bytes: &compressed,
                        raw_ciphertext: &item.payload,
                        now_ms,
                        rebase_apply_mode: false,
                        force_apply_as_remote: false,
                        advance_cursor: true,
                    },
                )
                .map_err(|e| RelayError::Network(e.to_string()))?;

                match outcome {
                    ApplyBatchOutcome::Applied(rep) => {
                        agg_tables.extend(rep.touched_tables);
                        agg_chats.extend(rep.touched_chat_ids);
                        if let Some(skew_ms) = rep.skew_notice_ms {
                            self.clock_skew_notice = Some(format!(
                                "Peer clock differs by {}s",
                                skew_ms.unsigned_abs() / 1000
                            ));
                        }
                    }
                    ApplyBatchOutcome::CloneConflict {
                        conflicting_local_batch_id,
                        remote_batch_id,
                        ..
                    } => {
                        // §3.5 Deterministic single-side clone resolution!
                        let force_remote = if conflicting_local_batch_id > remote_batch_id {
                            // THIS copy rotates its device_id and re-stamps its outbox.
                            let new_dev = generate_device_id()
                                .map_err(|e| RelayError::Network(e.to_string()))?;
                            self.cred_store
                                .set_secret_verified(KEY_SYNC_DEVICE_ID, &new_dev)
                                .map_err(RelayError::Network)?;
                            let (old_dev, _) = rotate_device_identity_and_restamp_outbox(
                                &conn,
                                &new_dev,
                                &self.config.install_fp,
                                now_ms,
                            )
                            .map_err(|e| RelayError::Network(e.to_string()))?;
                            (self.on_event)(SyncEvent::DeviceIdentityRotated {
                                old_device_id: old_dev,
                                new_device_id: new_dev,
                            });
                            false
                        } else {
                            // Peer copy will rotate; keep our device_id and apply peer's batch as remote!
                            true
                        };

                        let retry = apply_verified_batch(
                            &conn,
                            self.registry(),
                            &ApplyBatchInput {
                                account_id: &account_id,
                                sync_epoch,
                                log_gen: cur_self.log_gen,
                                server_seq: item.server_seq,
                                batch: &batch,
                                compressed_bytes: &compressed,
                                raw_ciphertext: &item.payload,
                                now_ms,
                                rebase_apply_mode: false,
                                force_apply_as_remote: force_remote,
                                advance_cursor: true,
                            },
                        )
                        .map_err(|e| RelayError::Network(e.to_string()))?;
                        if let ApplyBatchOutcome::Applied(rep) = retry {
                            agg_tables.extend(rep.touched_tables);
                            agg_chats.extend(rep.touched_chat_ids);
                        }
                    }
                    ApplyBatchOutcome::AlreadyAppliedLocalEcho
                    | ApplyBatchOutcome::Staged { .. }
                    | ApplyBatchOutcome::Quarantined { .. } => {}
                }
            }

            if !page.header.has_more {
                // Check Catch-Up Sweep Barrier (§5.5 / §6.4):
                // ONLY clear barrier & notify AgentEngine once has_more == false AND sync_staging is empty!
                let cur_self =
                    load_sync_self(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
                let staged_remaining: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM sync_staging WHERE account_id = ?1",
                        params![&account_id],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                if staged_remaining == 0
                    && (self.startup_catchup_pending || cur_self.restore_catchup_active)
                {
                    let _ = conn.execute(
                        "UPDATE sync_self SET restore_catchup_active = 0 WHERE id = 1",
                        [],
                    );
                    self.startup_catchup_pending = false;
                    if !agg_tables.is_empty() || !agg_chats.is_empty() {
                        (self.on_event)(SyncEvent::RemoteApplied {
                            touched_tables: std::mem::take(&mut agg_tables),
                            touched_chat_ids: std::mem::take(&mut agg_chats),
                        });
                    }
                    (self.on_event)(SyncEvent::CatchupComplete {
                        device_id: cur_self.device_id,
                    });
                }
                break;
            }
        }

        if !agg_tables.is_empty() || !agg_chats.is_empty() {
            (self.on_event)(SyncEvent::RemoteApplied {
                touched_tables: agg_tables,
                touched_chat_ids: agg_chats,
            });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_aead_failure_on_batch(
        &mut self,
        conn: &Connection,
        self_row: &SyncSelfRow,
        relay_url: &str,
        account_id: &str,
        auth_token: &str,
        enc_key: &[u8; 32],
        relay_token: Option<&str>,
        server_seq: i64,
        batch_id: &str,
        origin: &str,
        raw_ciphertext: &[u8],
        now_ms: i64,
    ) -> Result<(), RelayError> {
        let remote_kc = self
            .transport
            .get_keycheck(relay_url, account_id, auth_token, relay_token)
            .await?;

        let Some(kc_bytes) = remote_kc else {
            // Keycheck disappeared on relay!
            self.paused_for_fatal = true;
            self.ws_rx = None;
            self.state = if self_row.keycheck_sha256.is_some() {
                SyncConnectionState::RelayKeycheckTampered
            } else {
                SyncConnectionState::WrongSyncKey
            };
            self.status_detail = Some("Relay keycheck sentinel missing".into());
            return Ok(());
        };

        let remote_sha = sha256_bytes(&kc_bytes);
        if let Some(ref pinned) = self_row.keycheck_sha256
            && pinned.as_slice() != &remote_sha[..]
        {
            self.paused_for_fatal = true;
            self.ws_rx = None;
            self.state = SyncConnectionState::RelayKeycheckTampered;
            self.status_detail = Some(
                "Relay keycheck sentinel changed unexpectedly; sync paused for safety".into(),
            );
            return Ok(());
        }

        if decrypt_keycheck(enc_key, account_id, &kc_bytes).is_err() {
            self.paused_for_fatal = true;
            self.ws_rx = None;
            self.state = SyncConnectionState::WrongSyncKey;
            self.status_detail = Some("Wrong Sync Key: failed to decrypt relay keycheck".into());
            return Ok(());
        }

        // Keycheck verified cleanly -> our key is valid and THIS single batch is corrupt!
        // Quarantine ONLY this batch and continue syncing subsequent batches (§3.2).
        self.quarantine_protocol_error(
            conn,
            account_id,
            self_row.log_gen,
            server_seq,
            batch_id,
            origin,
            raw_ciphertext,
            "AEAD decryption failed on single batch (keycheck verified)",
            now_ms,
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn quarantine_protocol_error(
        &self,
        conn: &Connection,
        account_id: &str,
        log_gen: i64,
        server_seq: i64,
        batch_id: &str,
        origin: &str,
        raw_ciphertext: &[u8],
        error: &str,
        now_ms: i64,
    ) -> Result<(), RelayError> {
        let tx = begin_immediate_retry(conn).map_err(|e| RelayError::Network(e.to_string()))?;
        tx.execute(
            "INSERT INTO sync_quarantine (
                account_id, log_gen, batch_id, server_seq, origin, ciphertext, error, received_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(account_id, log_gen, batch_id) DO UPDATE SET
                server_seq  = excluded.server_seq,
                ciphertext  = excluded.ciphertext,
                error       = excluded.error,
                received_ms = excluded.received_ms",
            params![
                account_id,
                log_gen,
                batch_id,
                server_seq,
                origin,
                raw_ciphertext,
                error,
                now_ms,
            ],
        )
        .map_err(|e| RelayError::Network(e.to_string()))?;
        tx.execute(
            "UPDATE sync_self SET
                received_server_seq  = MAX(received_server_seq, ?1),
                last_server_batch_id = ?2
             WHERE id = 1",
            params![server_seq, batch_id],
        )
        .map_err(|e| RelayError::Network(e.to_string()))?;
        tx.commit()
            .map_err(|e| RelayError::Network(e.to_string()))?;
        Ok(())
    }

    /// §4.3 Resumable `409 Conflict` continuity recovery (PITR rollback / log reset):
    /// 1. Re-verify `GET /keycheck` against local pinned `keycheck_sha256` FIRST (never upload on tamper/404!).
    /// 2. Persist `recovery_409_pending = 1`, increment `log_gen += 1` (first entry only) WITHOUT clearing receipts!
    /// 3. Reset cursors to 0, pull from 0 collecting `RelayPresenceSet` (if network fails mid-pull,
    ///    `recovery_409_pending` remains 1 so next cycle resumes deduped recovery instead of full re-announce!).
    /// 4. Re-announce ONLY missing or locally newer rows/cells, then clear `recovery_409_pending = 0`.
    async fn recover_from_409_cursor_diverged(&mut self) -> Result<(), RelayError> {
        let Some(ref act) = self.active else {
            return Ok(());
        };
        let relay_url = act.relay_url.clone();
        let account_id = act.keys.account_id.clone();
        let auth_token = act.keys.auth_token.clone();
        let enc_key = *act.keys.enc_key;
        let relay_token = act.relay_access_token.clone();

        // Step 1: Mandatory pinned keycheck re-verification before ANY upload!
        let remote_kc = self
            .transport
            .get_keycheck(
                &relay_url,
                &account_id,
                &auth_token,
                relay_token.as_deref().map(String::as_str),
            )
            .await?;

        let conn = self.open_db().map_err(RelayError::Network)?;
        let self_row = load_sync_self(&conn).map_err(|e| RelayError::Network(e.to_string()))?;

        let Some(kc_bytes) = remote_kc else {
            self.paused_for_fatal = true;
            self.ws_rx = None;
            self.state = SyncConnectionState::RelayKeycheckTampered;
            self.status_detail = Some(
                "Relay keycheck missing during 409 recovery; refusing to re-upload".into(),
            );
            return Ok(());
        };
        let remote_sha = sha256_bytes(&kc_bytes);
        if let Some(ref pinned) = self_row.keycheck_sha256
            && pinned.as_slice() != &remote_sha[..]
        {
            self.paused_for_fatal = true;
            self.ws_rx = None;
            self.state = SyncConnectionState::RelayKeycheckTampered;
            self.status_detail = Some(
                "Relay keycheck changed during 409 recovery; refusing to re-upload".into(),
            );
            return Ok(());
        }
        if decrypt_keycheck(&enc_key, &account_id, &kc_bytes).is_err() {
            self.paused_for_fatal = true;
            self.ws_rx = None;
            self.state = SyncConnectionState::WrongSyncKey;
            return Ok(());
        }

        // Step 2: Persist `recovery_409_pending = 1`, increment `log_gen += 1` on initial entry,
        // and reset pull/backfill cursors to 0 WITHOUT clearing `sync_local_receipts`!
        {
            let tx = begin_immediate_retry(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
            let log_gen_delta: i64 = if self_row.recovery_409_pending { 0 } else { 1 };
            tx.execute(
                "UPDATE sync_self SET
                    log_gen              = log_gen + ?1,
                    received_server_seq  = 0,
                    applied_server_seq   = 0,
                    last_server_batch_id = '',
                    backfill_done        = 0,
                    backfill_cursor      = '',
                    recovery_409_pending = 1
                 WHERE id = 1",
                params![log_gen_delta],
            )
            .map_err(|e| RelayError::Network(e.to_string()))?;
            tx.commit()
                .map_err(|e| RelayError::Network(e.to_string()))?;
        }
        drop(conn);

        // Step 3: Pull from 0 collecting everything already present on relay.
        let mut presence = RelayPresenceSet::default();
        Box::pin(self.pull_all_pages(Some(&mut presence))).await?;
        if self.paused_for_fatal {
            return Ok(());
        }

        // Step 4: Deduped re-announce emitting ONLY missing or locally newer rows/cells,
        // then clear `recovery_409_pending = 0` once complete!
        let conn = self.open_db().map_err(RelayError::Network)?;
        let now_ms = Utc::now().timestamp_millis();
        while !matches!(
            backfill_next_chunk(&conn, self.registry(), now_ms, Some(&presence))
                .map_err(|e| RelayError::Network(e.to_string()))?,
            BackfillStep::Complete
        ) {}
        conn.execute("UPDATE sync_self SET recovery_409_pending = 0 WHERE id = 1", [])
            .map_err(|e| RelayError::Network(e.to_string()))?;
        Ok(())
    }

    async fn push_pending_outbox(&mut self, ignore_backoff: bool) -> Result<(), RelayError> {
        loop {
            let Some(ref act) = self.active else {
                return Ok(());
            };
            let relay_url = act.relay_url.clone();
            let account_id = act.keys.account_id.clone();
            let auth_token = act.keys.auth_token.clone();
            let enc_key = *act.keys.enc_key;
            let relay_token = act.relay_access_token.clone();
            let sync_epoch = act.sync_epoch;

            let now_ms = Utc::now().timestamp_millis();
            let retry_cutoff_ms = if ignore_backoff { i64::MAX } else { now_ms };
            let conn = self.open_db().map_err(RelayError::Network)?;
            let self_row = load_sync_self(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
            if self_row.account_id != account_id || self_row.sync_epoch != sync_epoch {
                return Ok(());
            }

            // Load up to 32 rows so we can assemble atomic multi-part groups intact without splitting!
            let rows: Vec<OutboxRow> = {
                let mut stmt = conn
                    .prepare(
                        "SELECT seq, group_id, batch_id, origin, created_hlc, payload_compressed, attempts
                         FROM sync_outbox
                         WHERE account_id = ?1 AND sync_epoch = ?2 AND next_retry_ms <= ?3
                         ORDER BY seq ASC
                         LIMIT 32",
                    )
                    .map_err(|e| RelayError::Network(e.to_string()))?;
                stmt.query_map(params![&account_id, sync_epoch, retry_cutoff_ms], |r| {
                    Ok(OutboxRow {
                        seq: r.get(0)?,
                        group_id: r.get(1)?,
                        batch_id: r.get(2)?,
                        origin: r.get(3)?,
                        created_hlc: r.get(4)?,
                        payload_compressed: r.get(5)?,
                        attempts: r.get(6)?,
                    })
                })
                .map_err(|e| RelayError::Network(e.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| RelayError::Network(e.to_string()))?
            };

            if rows.is_empty() {
                return Ok(());
            }

            // Group contiguous rows belonging to the same `group_id` into atomic units, then
            // pack units into one POST /push request (<= 16 batches, <= 2 MiB wire bytes,
            // and all batches sharing the exact same `origin` device_id!).
            let first_origin = rows[0].origin.clone();
            let mut selected_units: Vec<Vec<OutboxRow>> = Vec::new();
            let mut selected: Vec<OutboxRow> = Vec::new();
            let mut selected_comp_lens: Vec<usize> = Vec::new();
            let mut idx = 0usize;

            while idx < rows.len() {
                if rows[idx].origin != first_origin {
                    break;
                }
                let unit_end = if let Some(ref gid) = rows[idx].group_id {
                    let mut end = idx + 1;
                    while end < rows.len() && rows[end].group_id.as_deref() == Some(gid.as_str()) {
                        end += 1;
                    }
                    end
                } else {
                    idx + 1
                };
                let unit = &rows[idx..unit_end];
                let mut cand_lens = selected_comp_lens.clone();
                for r in unit {
                    cand_lens.push(r.payload_compressed.len());
                }
                let fits_count = selected.len() + unit.len() <= MAX_BATCHES_PER_PUSH;
                let fits_wire = exact_push_wire_bytes(&cand_lens) <= MAX_PUSH_WIRE_BYTES;
                if fits_count && fits_wire {
                    for r in unit {
                        selected_comp_lens.push(r.payload_compressed.len());
                        selected.push(r.clone());
                    }
                    selected_units.push(unit.to_vec());
                    idx = unit_end;
                } else if selected.is_empty() {
                    // Single unit exceeds relay caps -> dead-letter the whole unit immediately!
                    self.dead_letter_outbox_rows(
                        &conn,
                        &account_id,
                        unit,
                        "outbox unit exceeds 2 MiB / 16-batch relay push limit",
                        now_ms,
                    )?;
                    idx = unit_end;
                    continue;
                } else {
                    break;
                }
            }

            if selected.is_empty() {
                continue;
            }

            let wire_items =
                Self::encrypt_outbox_rows(&enc_key, &account_id, &selected)?;
            drop(conn);

            match self
                .transport
                .push(
                    &relay_url,
                    &account_id,
                    &auth_token,
                    relay_token.as_deref().map(String::as_str),
                    &first_origin,
                    wire_items,
                )
                .await
            {
                Ok(resp) => {
                    self.high_water_warning = resp.high_water;
                    self.ack_pushed_batches(&account_id, sync_epoch, &resp.acked)?;
                }
                Err(RelayError::PermanentClientError { status, message }) => {
                    // Isolate offending atomic unit(s) BEFORE dead-lettering so a bad batch in a
                    // packed multi-unit push NEVER drops innocent sibling batches!
                    if selected_units.len() <= 1 {
                        let conn = self.open_db().map_err(RelayError::Network)?;
                        let cur_self = load_sync_self(&conn)
                            .map_err(|e| RelayError::Network(e.to_string()))?;
                        if cur_self.account_id != account_id || cur_self.sync_epoch != sync_epoch {
                            return Ok(());
                        }
                        self.dead_letter_outbox_rows(
                            &conn,
                            &account_id,
                            &selected,
                            &format!("HTTP {status}: {message}"),
                            Utc::now().timestamp_millis(),
                        )?;
                    } else {
                        for unit in &selected_units {
                            let unit_items =
                                Self::encrypt_outbox_rows(&enc_key, &account_id, unit)?;
                            match self
                                .transport
                                .push(
                                    &relay_url,
                                    &account_id,
                                    &auth_token,
                                    relay_token.as_deref().map(String::as_str),
                                    &first_origin,
                                    unit_items,
                                )
                                .await
                            {
                                Ok(u_resp) => {
                                    self.high_water_warning = u_resp.high_water;
                                    self.ack_pushed_batches(
                                        &account_id,
                                        sync_epoch,
                                        &u_resp.acked,
                                    )?;
                                }
                                Err(RelayError::PermanentClientError {
                                    status: u_status,
                                    message: u_msg,
                                }) => {
                                    let conn = self.open_db().map_err(RelayError::Network)?;
                                    let cur_self = load_sync_self(&conn)
                                        .map_err(|e| RelayError::Network(e.to_string()))?;
                                    if cur_self.account_id != account_id
                                        || cur_self.sync_epoch != sync_epoch
                                    {
                                        return Ok(());
                                    }
                                    self.dead_letter_outbox_rows(
                                        &conn,
                                        &account_id,
                                        unit,
                                        &format!("HTTP {u_status}: {u_msg}"),
                                        Utc::now().timestamp_millis(),
                                    )?;
                                }
                                Err(
                                    err @ (RelayError::Network(_)
                                    | RelayError::ServerError { .. }),
                                ) => {
                                    self.record_outbox_backoff(
                                        &account_id,
                                        sync_epoch,
                                        unit,
                                        &err.to_string(),
                                    )?;
                                    return Err(err);
                                }
                                Err(other) => return Err(other),
                            }
                        }
                    }
                    // Continue draining subsequent unaffected outbox entries!
                }
                Err(err @ (RelayError::Network(_) | RelayError::ServerError { .. })) => {
                    self.record_outbox_backoff(&account_id, sync_epoch, &selected, &err.to_string())?;
                    return Err(err);
                }
                Err(other) => return Err(other),
            }
        }
    }

    fn encrypt_outbox_rows(
        enc_key: &[u8; 32],
        account_id: &str,
        rows: &[OutboxRow],
    ) -> Result<Vec<PushBatchItem>, RelayError> {
        let mut wire_items = Vec::with_capacity(rows.len());
        for row in rows {
            let ct = encrypt_batch_payload(
                enc_key,
                account_id,
                &row.batch_id,
                &row.origin,
                &row.payload_compressed,
            )
            .map_err(|e| RelayError::WireFormat(e.to_string()))?;
            wire_items.push(PushBatchItem {
                batch_id: row.batch_id.clone(),
                payload: ct,
            });
        }
        Ok(wire_items)
    }

    fn ack_pushed_batches(
        &self,
        account_id: &str,
        sync_epoch: i64,
        acked: &[crate::protocol::PushAckItem],
    ) -> Result<(), RelayError> {
        // Epoch-fenced ACK deletion: NEVER delete outbox rows if account/epoch changed while in flight!
        let conn = self.open_db().map_err(RelayError::Network)?;
        let cur_self = load_sync_self(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
        if cur_self.account_id != account_id || cur_self.sync_epoch != sync_epoch {
            return Ok(());
        }
        let tx = begin_immediate_retry(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
        let mut max_acked_hlc = 0i64;
        for ack in acked {
            if let Ok(Some((h, comp))) = tx
                .query_row(
                    "SELECT created_hlc, payload_compressed FROM sync_outbox
                     WHERE account_id = ?1 AND sync_epoch = ?2 AND batch_id = ?3",
                    params![account_id, sync_epoch, &ack.batch_id],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)),
                )
                .optional()
            {
                max_acked_hlc = max_acked_hlc.max(h);
                if let Ok((batch, _)) =
                    decompress_batch_bounded(&comp, MAX_BATCH_DECOMPRESSED_BYTES)
                {
                    mark_batch_ops_synced_on_tx(&tx, &batch.origin, &batch.ops)
                        .map_err(|e| RelayError::Network(e.to_string()))?;
                }
            }
            tx.execute(
                "DELETE FROM sync_outbox
                 WHERE account_id = ?1 AND sync_epoch = ?2 AND batch_id = ?3",
                params![account_id, sync_epoch, &ack.batch_id],
            )
            .map_err(|e| RelayError::Network(e.to_string()))?;
        }
        tx.execute(
            "UPDATE sync_self
             SET last_sync_ms    = ?1,
                 last_synced_hlc = MAX(last_synced_hlc, ?2)
             WHERE id = 1",
            params![Utc::now().timestamp_millis(), max_acked_hlc],
        )
        .map_err(|e| RelayError::Network(e.to_string()))?;
        tx.commit()
            .map_err(|e| RelayError::Network(e.to_string()))?;
        Ok(())
    }

    fn record_outbox_backoff(
        &self,
        account_id: &str,
        sync_epoch: i64,
        rows: &[OutboxRow],
        err_msg: &str,
    ) -> Result<(), RelayError> {
        let conn = self.open_db().map_err(RelayError::Network)?;
        let cur_self = load_sync_self(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
        if cur_self.account_id == account_id && cur_self.sync_epoch == sync_epoch {
            let tx = begin_immediate_retry(&conn).map_err(|e| RelayError::Network(e.to_string()))?;
            let now = Utc::now().timestamp_millis();
            for row in rows {
                let next_attempts = row.attempts + 1;
                let backoff_ms = (1_000i64 << next_attempts.clamp(1, 6)).min(60_000);
                tx.execute(
                    "UPDATE sync_outbox SET attempts = ?1, next_retry_ms = ?2, last_error = ?3
                     WHERE seq = ?4",
                    params![next_attempts, now + backoff_ms, err_msg, row.seq],
                )
                .map_err(|e| RelayError::Network(e.to_string()))?;
            }
            tx.commit()
                .map_err(|e| RelayError::Network(e.to_string()))?;
        }
        Ok(())
    }

    fn dead_letter_outbox_rows(
        &self,
        conn: &Connection,
        account_id: &str,
        rows: &[OutboxRow],
        error_msg: &str,
        now_ms: i64,
    ) -> Result<(), RelayError> {
        let tx = begin_immediate_retry(conn).map_err(|e| RelayError::Network(e.to_string()))?;
        let mut group_ids: BTreeSet<String> = BTreeSet::new();
        for r in rows {
            if let Some(ref gid) = r.group_id {
                group_ids.insert(gid.clone());
            }
            tx.execute(
                "INSERT INTO sync_local_dead_letter (
                    account_id, batch_id, group_id, created_hlc, payload_compressed, error, failed_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(account_id, batch_id) DO UPDATE SET
                    error = excluded.error,
                    failed_ms = excluded.failed_ms",
                params![
                    account_id,
                    &r.batch_id,
                    &r.group_id,
                    r.created_hlc,
                    &r.payload_compressed,
                    error_msg,
                    now_ms,
                ],
            )
            .map_err(|e| RelayError::Network(e.to_string()))?;
            tx.execute("DELETE FROM sync_outbox WHERE seq = ?1", params![r.seq])
                .map_err(|e| RelayError::Network(e.to_string()))?;
        }
        // Also sweep ANY remaining outbox parts belonging to the same `group_id` so half a group
        // can NEVER be pushed!
        for gid in group_ids {
            tx.execute(
                "INSERT INTO sync_local_dead_letter (
                    account_id, batch_id, group_id, created_hlc, payload_compressed, error, failed_ms
                 )
                 SELECT account_id, batch_id, group_id, created_hlc, payload_compressed, ?1, ?2
                 FROM sync_outbox
                 WHERE account_id = ?3 AND group_id = ?4
                 ON CONFLICT(account_id, batch_id) DO UPDATE SET
                    error = excluded.error,
                    failed_ms = excluded.failed_ms",
                params![error_msg, now_ms, account_id, &gid],
            )
            .map_err(|e| RelayError::Network(e.to_string()))?;
            tx.execute(
                "DELETE FROM sync_outbox WHERE account_id = ?1 AND group_id = ?2",
                params![account_id, &gid],
            )
            .map_err(|e| RelayError::Network(e.to_string()))?;
        }
        tx.commit()
            .map_err(|e| RelayError::Network(e.to_string()))?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Hydration Snapshot Builder (Zero Plaintext Secrets!)
    // -------------------------------------------------------------------------

    fn emit_hydration(&self) {
        let h = self.build_hydration();
        (self.on_event)(SyncEvent::Hydrated(Box::new(h)));
    }

    fn build_hydration(&self) -> SyncHydration {
        let Ok(conn) = self.open_db() else {
            return SyncHydration {
                state: self.state.clone(),
                status_detail: self.status_detail.clone(),
                ..Default::default()
            };
        };
        let Ok(self_row) = load_sync_self(&conn) else {
            return SyncHydration {
                state: self.state.clone(),
                status_detail: self.status_detail.clone(),
                ..Default::default()
            };
        };

        let configured = !self_row.account_id.is_empty();
        let account_fingerprint = self
            .active
            .as_ref()
            .map(|a| a.keys.account_fp.clone())
            .unwrap_or_default();
        let relay_host = extract_relay_host(&self_row.relay_url);

        let pending_outbox_count: usize = if configured {
            conn.query_row(
                "SELECT COUNT(*) FROM sync_outbox WHERE account_id = ?1 AND sync_epoch = ?2",
                params![&self_row.account_id, self_row.sync_epoch],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize
        } else {
            0
        };
        let quarantined_count: usize = if configured {
            conn.query_row(
                "SELECT COUNT(*) FROM sync_quarantine WHERE account_id = ?1",
                params![&self_row.account_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize
        } else {
            0
        };
        let deferred_count: usize = if configured {
            conn.query_row(
                "SELECT COUNT(*) FROM sync_deferred_ops WHERE account_id = ?1",
                params![&self_row.account_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize
        } else {
            0
        };
        let local_dead_letter_count: usize = if configured {
            conn.query_row(
                "SELECT COUNT(*) FROM sync_local_dead_letter WHERE account_id = ?1",
                params![&self_row.account_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize
        } else {
            0
        };
        let rebase_buffer_count = if configured {
            count_rebase_buffer(&conn, &self_row.account_id).unwrap_or(0)
        } else {
            0
        };

        let devices: Vec<SyncDeviceRecord> = conn
            .prepare(
                "SELECT device_id, name, platform, last_seen_ms, hidden
                 FROM sync_devices
                 WHERE hidden = 0
                 ORDER BY last_seen_ms DESC, device_id ASC",
            )
            .ok()
            .and_then(|mut stmt| {
                stmt.query_map([], |r| {
                    let dev_id: String = r.get(0)?;
                    let name: String = r.get(1)?;
                    let platform: String = r.get(2)?;
                    let last_seen_ms: i64 = r.get(3)?;
                    let hidden = r.get::<_, i64>(4)? != 0;
                    Ok(SyncDeviceRecord {
                        is_this_device: dev_id == self_row.device_id,
                        short_id: short_device_id(&dev_id),
                        device_id: dev_id,
                        name,
                        platform,
                        last_seen_ms,
                        last_seen_label: format_relative_ms(last_seen_ms),
                        hidden,
                    })
                })
                .ok()
                .map(|it| it.flatten().collect())
            })
            .unwrap_or_default();

        SyncHydration {
            configured,
            state: if configured {
                self.state.clone()
            } else {
                SyncConnectionState::NotConfigured
            },
            device_short_id: short_device_id(&self_row.device_id),
            device_id: self_row.device_id,
            device_name: self_row.device_name,
            account_fingerprint,
            relay_host,
            pending_outbox_count,
            applied_server_seq: self_row.applied_server_seq,
            quarantined_count,
            deferred_count,
            local_dead_letter_count,
            rebase_buffer_count,
            high_water_warning: self.high_water_warning,
            clock_skew_notice: self.clock_skew_notice.clone(),
            last_sync_label: format_relative_ms(self_row.last_sync_ms),
            status_detail: self.status_detail.clone(),
            devices,
            join_preview: None,
        }
    }
}

#[derive(Clone)]
struct OutboxRow {
    seq: i64,
    group_id: Option<String>,
    batch_id: String,
    origin: String,
    created_hlc: i64,
    payload_compressed: Vec<u8>,
    attempts: i64,
}

fn short_device_id(device_id: &str) -> String {
    device_id.chars().take(8).collect()
}

fn extract_relay_host(relay_url: &str) -> String {
    if relay_url.is_empty() {
        return String::new();
    }
    url::Url::parse(relay_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| relay_url.to_string())
}

fn format_relative_ms(ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return "Never".into();
    }
    let now = Utc::now().timestamp_millis();
    let diff_s = (now - ts_ms).max(0) / 1000;
    if diff_s < 5 {
        "Just now".into()
    } else if diff_s < 60 {
        format!("{diff_s}s ago")
    } else if diff_s < 3600 {
        format!("{}m ago", diff_s / 60)
    } else if diff_s < 86_400 {
        format!("{}h ago", diff_s / 3600)
    } else {
        format!("{}d ago", diff_s / 86_400)
    }
}
