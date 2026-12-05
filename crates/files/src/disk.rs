//! Platform-agnostic `Disk` capability, safe no-overwrite `RealDisk` (macOS + Android/Linux),
//! and deterministic in-memory `MemDisk` for unit/headless/GPUI/JNI tests.
//!
//! Safety invariants enforced on every write:
//! - Never silently overwrite an existing destination (`O_EXCL` for files, `create_dir` for dirs,
//!   `renamex_np(RENAME_EXCL)` on macOS, `renameat2(RENAME_NOREPLACE)` on Linux/Android).
//! - Case-only renames on case-insensitive volumes (APFS) relax exclusivity ONLY when both paths
//!   differ solely in case AND refer to the exact same `(dev, ino)` object via `symlink_metadata`.
//! - Symlinks are copied as symlinks (never dereferenced); FIFOs, sockets, and devices are refused.
//! - Partial copies created by a failing call are swept cleanly; pre-existing destinations are
//!   never touched.
//! - Cross-filesystem moves (`EXDEV`) copy first, then trash (macOS) or delete (Android) source;
//!   once copy completes, the destination is NEVER deleted if source cleanup partially fails.

use std::collections::BTreeMap;
#[cfg(unix)]
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use superapp_core::{
    FileEntry, FileFingerprint, FileKind, FileSort, format_unix_date_utc, sort_file_entries,
};

use crate::path::{default_home_dir, display_path_with_home, real_path_is_inside};

/// Stable filesystem object identity (`st_dev`, `st_ino`) used to verify undo targets and
/// APFS case-only renames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
}

/// Outcome error for identity-verified mutations (`move_if_id`, `trash_if_id`, `remove_empty_dir_if_id`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdOpError {
    /// Operation failed and the original item remains untouched at its original path (or never existed).
    Failed(String),
    /// Operation failed after atomic claim AND a concurrent writer refilled the original path so
    /// restoring back to `from` failed; the original item is safely preserved at `preserved_path`!
    FailedPreserved {
        reason: String,
        preserved_path: PathBuf,
    },
}

impl IdOpError {
    pub fn is_terminal_identity_mismatch(&self) -> bool {
        match self {
            Self::Failed(msg) => {
                msg.contains("is no longer there")
                    || msg.contains("was replaced by a different object")
                    || msg.contains("is unavailable on this filesystem")
            }
            Self::FailedPreserved { .. } => false,
        }
    }
}

impl std::fmt::Display for IdOpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(msg) => f.write_str(msg),
            Self::FailedPreserved {
                reason,
                preserved_path,
            } => write!(
                f,
                "{reason} (original item preserved at {})",
                preserved_path.display()
            ),
        }
    }
}

/// Abstract filesystem backend shared by `FilesEngine`, viewers, and agent tools.
pub trait Disk: Send + Sync {
    /// Device home root (`~` maps here).
    fn home_dir(&self) -> PathBuf;

    /// True when `trash()` is supported on this platform (macOS & `MemDisk` with trash).
    fn trash_supported(&self) -> bool;

    /// True ONLY for the in-memory `MemDisk` test backend (NEVER `RealDisk`).
    fn is_virtual_mem_disk(&self) -> bool {
        false
    }

    /// True when atomic identity-verified Undo claims (`*_if_id`) are supported on `path`'s
    /// filesystem (always true for `MemDisk`; for `RealDisk`, true iff an isolated same-device
    /// `TrustedStageRoot` exists on `path`'s parent volume — false on FAT/exFAT and bind-mounted
    /// Android shared storage so Undo is cleanly disabled in the UI instead of failing later).
    fn undo_claim_supported_for_path(&self, _path: &Path) -> bool {
        true
    }

    /// Lists entries inside `dir` sorted directories-first, name-ascending.
    fn list_dir(&self, dir: &Path) -> Result<Vec<FileEntry>, String>;

    /// Stats one path (`None` if absent). Resolves symlinks for target info while preserving
    /// symlink flags; dangling symlinks still return `Some(...)` with `broken_symlink = true`.
    fn stat(&self, path: &Path) -> Result<Option<FileEntry>, String>;

    /// Returns object identity of the path itself (`symlink_metadata`, never following symlinks).
    fn file_id(&self, path: &Path) -> Result<Option<FileId>, String>;

    /// Returns a content-change fingerprint (`dev`, `ino`, `size`, `mtime`) following symlinks
    /// so `files.card` refreshes skip reparsing unchanged files.
    fn file_fingerprint(&self, path: &Path) -> Result<Option<FileFingerprint>, String>;

    /// Reads up to `max` bytes from `path` (non-blocking open + `fstat` regular-file check).
    fn read_file(&self, path: &Path, max: usize) -> Result<Vec<u8>, String>;

    /// Reads up to `max` bytes starting at `offset` without re-reading from byte 0.
    fn read_file_range(&self, path: &Path, offset: u64, max: usize) -> Result<Vec<u8>, String> {
        let cap = (offset as usize).saturating_add(max);
        let all = self.read_file(path, cap)?;
        let start = (offset as usize).min(all.len());
        Ok(all[start..].to_vec())
    }

    /// Creates exactly one directory (`create_dir`, never `create_dir_all`).
    fn make_dir(&self, path: &Path) -> Result<(), String>;

    /// Copies a file, symlink, or directory tree without overwriting.
    fn copy_path(&self, from: &Path, to: &Path) -> Result<(), String>;

    /// Copies with per-chunk / per-entry cooperative cancellation.
    fn copy_path_cancellable(
        &self,
        from: &Path,
        to: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), String> {
        self.copy_path(from, to)
    }

    /// Moves/renames `from` to `to` without overwriting (except APFS case-only same object).
    fn move_path(&self, from: &Path, to: &Path) -> Result<(), String>;

    /// Moves/renames with cooperative cancellation during cross-device copy fallback.
    fn move_path_cancellable(
        &self,
        from: &Path,
        to: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), String> {
        self.move_path(from, to)
    }

    /// Moves `path` to OS Trash and returns the exact resulting path inside Trash.
    fn trash(&self, path: &Path) -> Result<PathBuf, String>;

    /// Permanently removes `path` (used on Android after explicit user confirmation).
    fn permanent_delete(&self, path: &Path) -> Result<(), String>;

    /// Removes a directory ONLY if empty (used strictly for undoing `make_dir`).
    fn remove_empty_dir(&self, path: &Path) -> Result<(), String>;

    /// Atomically claims `from` off its live pathname, verifies its `(dev, ino)` matches
    /// `expected_id` (restoring untouched on mismatch or returning `FailedPreserved`), and moves it
    /// to `to` without overwriting.
    fn move_if_id(&self, from: &Path, to: &Path, expected_id: FileId) -> Result<(), IdOpError>;

    /// Atomically claims `path` off its live pathname, verifies its `(dev, ino)` matches
    /// `expected_id` (restoring untouched on mismatch or returning `FailedPreserved`), and moves it
    /// to OS Trash.
    fn trash_if_id(&self, path: &Path, expected_id: FileId) -> Result<PathBuf, IdOpError>;

    /// Atomically claims `path`, verifies `(dev, ino) == expected_id`, and removes it ONLY if empty
    /// (restoring untouched on mismatch or non-empty error, or returning `FailedPreserved`).
    fn remove_empty_dir_if_id(&self, path: &Path, expected_id: FileId) -> Result<(), IdOpError>;

    /// Atomically writes/replaces a text file via staged temp file + rename.
    fn replace_file(
        &self,
        path: &Path,
        expected_original: Option<&[u8]>,
        bytes: &[u8],
        create_only: bool,
    ) -> Result<(), String>;
}

// ---------------------------------------------------------------------------
// RealDisk (macOS + Android / Linux)
// ---------------------------------------------------------------------------

pub struct RealDisk {
    home: PathBuf,
    writes_allowed: bool,
    /// Per-device pinned trusted private staging directories (`st_dev -> TrustedStageRoot`),
    /// verified with `O_NOFOLLOW` non-substitutable ancestor chains and `0700` ownership.
    #[cfg(unix)]
    staging_roots: Mutex<HashMap<u64, Arc<TrustedStageRoot>>>,
    /// Strictly durable, non-temp app/owner-isolated backup root used exclusively for cross-device
    /// byte-copy backups before non-isolated in-place overwrites (never shares temp staging roots).
    #[cfg(unix)]
    durable_backup_root: Mutex<Option<Arc<TrustedStageRoot>>>,
    /// Test-only switch simulating a filesystem with no isolated staging directory (e.g. macOS
    /// FAT32/exFAT or Android `/storage/` FUSE when `Android/data` is bind-mounted separately).
    #[cfg(all(unix, test))]
    force_non_isolated_fs_for_test: bool,
}

impl RealDisk {
    pub fn new() -> Self {
        Self {
            home: default_home_dir(),
            writes_allowed: true,
            #[cfg(unix)]
            staging_roots: Mutex::new(HashMap::new()),
            #[cfg(unix)]
            durable_backup_root: Mutex::new(None),
            #[cfg(all(unix, test))]
            force_non_isolated_fs_for_test: false,
        }
    }

    pub fn with_home(home: PathBuf) -> Self {
        Self {
            home,
            writes_allowed: true,
            #[cfg(unix)]
            staging_roots: Mutex::new(HashMap::new()),
            #[cfg(unix)]
            durable_backup_root: Mutex::new(None),
            #[cfg(all(unix, test))]
            force_non_isolated_fs_for_test: false,
        }
    }

    /// Read-only real disk for scripted runs without `--demo-disk`.
    pub fn read_only() -> Self {
        Self {
            home: default_home_dir(),
            writes_allowed: false,
            #[cfg(unix)]
            staging_roots: Mutex::new(HashMap::new()),
            #[cfg(unix)]
            durable_backup_root: Mutex::new(None),
            #[cfg(all(unix, test))]
            force_non_isolated_fs_for_test: false,
        }
    }

    fn require_writes(&self) -> Result<(), String> {
        if self.writes_allowed {
            Ok(())
        } else {
            Err("this run may not write to the disk — a script wants --demo-disk".into())
        }
    }

    /// Canonical `(dev, ino)` + lexical ancestor guard protecting `/`, `home`, and EVERY ancestor
    /// of `home` (e.g. `/Users`, `/storage`, `/storage/emulated`) even through trailing slashes or symlinks.
    fn is_protected_root_or_home(&self, path: &Path) -> bool {
        let cleaned = clean_path(path);
        let cleaned_home = clean_path(&self.home);
        if cleaned == Path::new("/") || cleaned_home.starts_with(&cleaned) {
            return true;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mut protected_ids: Vec<(u64, u64)> = Vec::new();
            for base in [Some(self.home.clone()), std::fs::canonicalize(&self.home).ok()]
                .into_iter()
                .flatten()
            {
                for anc in base.ancestors() {
                    if let Ok(m) = std::fs::metadata(anc) {
                        let id = (m.dev(), m.ino());
                        if !protected_ids.contains(&id) {
                            protected_ids.push(id);
                        }
                    }
                }
            }
            for m in [
                std::fs::symlink_metadata(path).ok(),
                std::fs::metadata(path).ok(),
            ]
            .into_iter()
            .flatten()
            {
                if protected_ids.contains(&(m.dev(), m.ino())) {
                    return true;
                }
            }
        }
        false
    }

    fn build_entry(&self, path: &Path, name: &str) -> Option<FileEntry> {
        let sym = std::fs::symlink_metadata(path).ok()?;
        let is_symlink = sym.file_type().is_symlink();
        let symlink_target = if is_symlink {
            std::fs::read_link(path)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        } else {
            None
        };
        let (meta, broken_symlink) = if is_symlink {
            match std::fs::metadata(path) {
                Ok(target_meta) => (target_meta, false),
                Err(_) => (sym, true),
            }
        } else {
            (sym, false)
        };
        let is_dir = meta.is_dir();
        let size_bytes = if is_dir { 0 } else { meta.len() };
        let modified_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        let (modified_label, modified_ymd) = format_unix_date_local(modified_secs);
        let kind = FileKind::from_name(name, is_dir);
        let hidden = name.starts_with('.');
        let read_only = meta.permissions().readonly();
        let display_path = display_path_with_home(&self.home, path);
        Some(FileEntry {
            name: name.to_string(),
            path: display_path,
            is_dir,
            is_symlink,
            symlink_target,
            broken_symlink,
            size_bytes,
            modified_secs,
            modified_label,
            modified_ymd,
            kind,
            hidden,
            read_only,
        })
    }
}

impl Default for RealDisk {
    fn default() -> Self {
        Self::new()
    }
}

impl Disk for RealDisk {
    fn home_dir(&self) -> PathBuf {
        self.home.clone()
    }

    fn trash_supported(&self) -> bool {
        cfg!(target_os = "macos")
    }

    fn undo_claim_supported_for_path(&self, path: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
            use std::os::unix::ffi::OsStrExt;
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("/"));
            let Ok(c_parent) = CString::new(parent.as_os_str().as_bytes()) else {
                return false;
            };
            let raw = open_dir_for_at_ops(&c_parent);
            if raw < 0 {
                return false;
            }
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
                return false;
            }
            self.trusted_staging_root_for_dev(st.st_dev as u64, parent, None)
                .is_ok()
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            true
        }
    }

    fn list_dir(&self, dir: &Path) -> Result<Vec<FileEntry>, String> {
        let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut out = Vec::new();
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if let Some(entry) = self.build_entry(&ent.path(), &name) {
                out.push(entry);
            }
        }
        sort_file_entries(&mut out, FileSort::NameAsc);
        Ok(out)
    }

    fn stat(&self, path: &Path) -> Result<Option<FileEntry>, String> {
        match std::fs::symlink_metadata(path) {
            Ok(_) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "/".into());
                Ok(self.build_entry(path, &name))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn file_id(&self, path: &Path) -> Result<Option<FileId>, String> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            match std::fs::symlink_metadata(path) {
                Ok(m) => Ok(Some(FileId {
                    dev: m.dev(),
                    ino: m.ino(),
                })),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!("{}: {e}", path.display())),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Ok(None)
        }
    }

    fn file_fingerprint(&self, path: &Path) -> Result<Option<FileFingerprint>, String> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            match std::fs::metadata(path) {
                Ok(m) => {
                    let (modified_secs, modified_nanos) = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or((0, 0), |d| (d.as_secs() as i64, d.subsec_nanos()));
                    Ok(Some(FileFingerprint {
                        dev: m.dev(),
                        ino: m.ino(),
                        size_bytes: m.len(),
                        modified_secs,
                        modified_nanos,
                    }))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!("{}: {e}", path.display())),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Ok(None)
        }
    }

    fn read_file(&self, path: &Path, max: usize) -> Result<Vec<u8>, String> {
        read_regular_file_bounded(path, max)
    }

    fn read_file_range(&self, path: &Path, offset: u64, max: usize) -> Result<Vec<u8>, String> {
        read_regular_file_range(path, offset, max)
    }

    fn make_dir(&self, path: &Path) -> Result<(), String> {
        self.require_writes()?;
        std::fs::create_dir(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!("{} is already there", path.display())
            } else {
                format!("{}: {e}", path.display())
            }
        })
    }

    fn copy_path(&self, from: &Path, to: &Path) -> Result<(), String> {
        self.copy_path_cancellable(from, to, None)
    }

    fn copy_path_cancellable(
        &self,
        from: &Path,
        to: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), String> {
        self.require_writes()?;
        #[cfg(unix)]
        self.refuse_if_contains_non_empty_staging_root(from, "copy")?;
        if real_path_is_inside(from, to) {
            return Err(format!("{} cannot be copied inside itself", from.display()));
        }
        ensure_dest_free(to)?;
        // Stage the entire copy (file, symlink, OR directory tree) inside our pinned trusted
        // private staging root on the destination filesystem using 100% FD-relative traversal,
        // then publish atomically via FD-relative `renameat_excl` ONLY once complete.
        // On cancellation, error, or destination collision we remove ONLY our staged entry via
        // FD-relative `remove_subtree_at` inside the trusted staging root — never touching `to`!
        #[cfg(unix)]
        {
            self.copy_via_private_staging(from, to, cancel)
        }
        #[cfg(not(unix))]
        {
            copy_via_private_staging(from, to, cancel)
        }
    }

    fn move_path(&self, from: &Path, to: &Path) -> Result<(), String> {
        self.move_path_cancellable(from, to, None)
    }

    fn move_path_cancellable(
        &self,
        from: &Path,
        to: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), String> {
        self.require_writes()?;
        if self.is_protected_root_or_home(from) || self.is_protected_root_or_home(to) {
            return Err("cannot move or rename a root or home directory".into());
        }
        #[cfg(unix)]
        self.refuse_if_contains_non_empty_staging_root(from, "move")?;
        if from == to {
            return Err(format!("{} is already there", to.display()));
        }
        // Check validated case-only rename BEFORE containment so renaming a directory
        // `Reports` -> `reports` on case-insensitive APFS is not falsely rejected as moving inside itself!
        if is_case_only_same_object(from, to) {
            return std::fs::rename(from, to).map_err(|e| format!("{}: {e}", from.display()));
        }
        if real_path_is_inside(from, to) {
            return Err(format!("{} cannot be moved inside itself", from.display()));
        }
        ensure_dest_free(to)?;
        match rename_excl(from, to) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(format!("{} is already there", to.display()))
            }
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                // True cross-volume move (`EXDEV`): copy via private staging + atomic publish,
                // then remove source. NEVER delete `to` after `copy_path` completes!
                self.copy_path_cancellable(from, to, cancel)?;
                let remove_res = if self.trash_supported() {
                    self.trash(from).map(|_| ())
                } else {
                    sweep_partial(from).map_err(|e| format!("{}: {e}", from.display()))
                };
                match remove_res {
                    Ok(()) => Ok(()),
                    Err(why) => Err(format!(
                        "copied to {}, but original partially remains at {}: {why}",
                        to.display(),
                        from.display()
                    )),
                }
            }
            Err(e) => Err(format!("{}: {e}", from.display())),
        }
    }

    fn trash(&self, path: &Path) -> Result<PathBuf, String> {
        self.require_writes()?;
        if self.is_protected_root_or_home(path) {
            return Err("cannot trash a root directory".into());
        }
        #[cfg(unix)]
        self.refuse_if_contains_non_empty_staging_root(path, "trash")?;
        #[cfg(target_os = "macos")]
        {
            macos_trash_item(path)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path;
            Err("OS Trash is not available on this platform".into())
        }
    }

    fn permanent_delete(&self, path: &Path) -> Result<(), String> {
        self.require_writes()?;
        if self.is_protected_root_or_home(path) {
            return Err("cannot delete a root directory".into());
        }
        #[cfg(unix)]
        self.refuse_if_contains_non_empty_staging_root(path, "delete")?;
        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.file_type().is_dir() {
            std::fs::remove_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))
        } else {
            std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))
        }
    }

    fn remove_empty_dir(&self, path: &Path) -> Result<(), String> {
        self.require_writes()?;
        if self.is_protected_root_or_home(path) {
            return Err("cannot remove a root or home directory".into());
        }
        #[cfg(unix)]
        self.refuse_if_contains_non_empty_staging_root(path, "remove")?;
        std::fs::remove_dir(path).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn move_if_id(&self, from: &Path, to: &Path, expected_id: FileId) -> Result<(), IdOpError> {
        self.require_writes().map_err(IdOpError::Failed)?;
        if self.is_protected_root_or_home(from) || self.is_protected_root_or_home(to) {
            return Err(IdOpError::Failed(
                "cannot move or rename a root or home directory".into(),
            ));
        }
        #[cfg(unix)]
        self.refuse_if_contains_non_empty_staging_root(from, "move")
            .map_err(IdOpError::Failed)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
            use std::os::unix::ffi::OsStrExt;

            let claimed = self.claim_for_id(from, expected_id)?;
            let to_parent = to
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("/"));
            let to_name = match to.file_name() {
                Some(n) => n,
                None => {
                    let err = format!("{} has no filename", to.display());
                    return match claimed.restore() {
                        Ok(()) => Err(IdOpError::Failed(err)),
                        Err(preserved_path) => Err(IdOpError::FailedPreserved {
                            reason: err,
                            preserved_path,
                        }),
                    };
                }
            };
            let (c_tp, c_tn) = match (
                CString::new(to_parent.as_os_str().as_bytes()),
                CString::new(to_name.as_bytes()),
            ) {
                (Ok(a), Ok(b)) => (a, b),
                _ => {
                    let err = format!("invalid NUL byte in path {}", to.display());
                    return match claimed.restore() {
                        Ok(()) => Err(IdOpError::Failed(err)),
                        Err(preserved_path) => Err(IdOpError::FailedPreserved {
                            reason: err,
                            preserved_path,
                        }),
                    };
                }
            };
            let dst_raw = open_dir_for_at_ops(&c_tp);
            if dst_raw < 0 {
                let err = format!("{}: {}", to.display(), std::io::Error::last_os_error());
                return match claimed.restore() {
                    Ok(()) => Err(IdOpError::Failed(err)),
                    Err(preserved_path) => Err(IdOpError::FailedPreserved {
                        reason: err,
                        preserved_path,
                    }),
                };
            }
            let dst_parent_fd = unsafe { OwnedFd::from_raw_fd(dst_raw) };
            match renameat_excl(
                claimed.claim_dir_fd.as_raw_fd(),
                &claimed.c_orig_name,
                dst_parent_fd.as_raw_fd(),
                &c_tn,
            ) {
                Ok(()) => {
                    claimed.cleanup_empty_claim_dir();
                    Ok(())
                }
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                    match self.move_path(&claimed.claimed_path, to) {
                        Ok(()) => {
                            claimed.cleanup_empty_claim_dir();
                            Ok(())
                        }
                        Err(err) => match claimed.restore() {
                            Ok(()) => Err(IdOpError::Failed(err)),
                            Err(preserved_path) => Err(IdOpError::FailedPreserved {
                                reason: err,
                                preserved_path,
                            }),
                        },
                    }
                }
                Err(e) => {
                    let err = if e.kind() == std::io::ErrorKind::AlreadyExists {
                        format!("{} is already there", to.display())
                    } else {
                        format!("{}: {e}", to.display())
                    };
                    match claimed.restore() {
                        Ok(()) => Err(IdOpError::Failed(err)),
                        Err(preserved_path) => Err(IdOpError::FailedPreserved {
                            reason: err,
                            preserved_path,
                        }),
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let claimed = claim_for_id_non_unix(from, expected_id)?;
            match self.move_path(&claimed.claimed_path, to) {
                Ok(()) => {
                    let _ = std::fs::remove_dir(&claimed.claim_dir);
                    Ok(())
                }
                Err(err) => match claimed.restore() {
                    Ok(()) => Err(IdOpError::Failed(err)),
                    Err(preserved_path) => Err(IdOpError::FailedPreserved {
                        reason: err,
                        preserved_path,
                    }),
                },
            }
        }
    }

    fn trash_if_id(&self, path: &Path, expected_id: FileId) -> Result<PathBuf, IdOpError> {
        self.require_writes().map_err(IdOpError::Failed)?;
        if self.is_protected_root_or_home(path) {
            return Err(IdOpError::Failed("cannot trash a root directory".into()));
        }
        #[cfg(unix)]
        self.refuse_if_contains_non_empty_staging_root(path, "trash")
            .map_err(IdOpError::Failed)?;
        #[cfg(unix)]
        let claimed = self.claim_for_id(path, expected_id)?;
        #[cfg(not(unix))]
        let claimed = claim_for_id_non_unix(path, expected_id)?;
        match self.trash(&claimed.claimed_path) {
            Ok(trash_real) => {
                claimed.cleanup_empty_claim_dir();
                Ok(trash_real)
            }
            Err(err) => match claimed.restore() {
                Ok(()) => Err(IdOpError::Failed(err)),
                Err(preserved_path) => Err(IdOpError::FailedPreserved {
                    reason: err,
                    preserved_path,
                }),
            },
        }
    }

    fn remove_empty_dir_if_id(&self, path: &Path, expected_id: FileId) -> Result<(), IdOpError> {
        self.require_writes().map_err(IdOpError::Failed)?;
        if self.is_protected_root_or_home(path) {
            return Err(IdOpError::Failed(
                "cannot remove a root or home directory".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let claimed = self.claim_for_id(path, expected_id)?;
            let rc = unsafe {
                libc::unlinkat(
                    claimed.claim_dir_fd.as_raw_fd(),
                    claimed.c_orig_name.as_ptr(),
                    libc::AT_REMOVEDIR,
                )
            };
            if rc == 0 {
                claimed.cleanup_empty_claim_dir();
                Ok(())
            } else {
                let err = format!("{}: {}", path.display(), std::io::Error::last_os_error());
                match claimed.restore() {
                    Ok(()) => Err(IdOpError::Failed(err)),
                    Err(preserved_path) => Err(IdOpError::FailedPreserved {
                        reason: err,
                        preserved_path,
                    }),
                }
            }
        }
        #[cfg(not(unix))]
        {
            let claimed = claim_for_id_non_unix(path, expected_id)?;
            match std::fs::remove_dir(&claimed.claimed_path) {
                Ok(()) => {
                    claimed.cleanup_empty_claim_dir();
                    Ok(())
                }
                Err(e) => {
                    let err = format!("{}: {e}", path.display());
                    match claimed.restore() {
                        Ok(()) => Err(IdOpError::Failed(err)),
                        Err(preserved_path) => Err(IdOpError::FailedPreserved {
                            reason: err,
                            preserved_path,
                        }),
                    }
                }
            }
        }
    }

    fn replace_file(
        &self,
        path: &Path,
        expected_original: Option<&[u8]>,
        bytes: &[u8],
        create_only: bool,
    ) -> Result<(), String> {
        self.require_writes()?;
        if self.is_protected_root_or_home(path) {
            return Err("cannot overwrite a root or home directory".into());
        }
        #[cfg(unix)]
        {
            self.replace_file_pinned(path, expected_original, bytes, create_only)
        }
        #[cfg(not(unix))]
        {
            replace_file_pinned(path, expected_original, bytes, create_only)
        }
    }
}

/// Formats Unix seconds in the machine's local timezone (`dd.mm.yyyy`, `YYYYMMDD`).
pub fn format_unix_date_local(secs: i64) -> (String, i32) {
    if secs <= 0 {
        return ("—".into(), 0);
    }
    #[cfg(unix)]
    {
        let t = secs as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let res = unsafe { libc::localtime_r(&t, &mut tm) };
        if !res.is_null() {
            let year = tm.tm_year + 1900;
            let month = tm.tm_mon + 1;
            let day = tm.tm_mday;
            return (
                format!("{day:02}.{month:02}.{year:04}"),
                year * 10_000 + month * 100 + day,
            );
        }
    }
    format_unix_date_utc(secs)
}

/// Safely opens a regular file with `O_NONBLOCK` + `fstat` regular-file verification
/// (defeating FIFO hangs and device reads) and reads up to `max` bytes.
pub fn read_regular_file_bounded(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    read_regular_file_range(path, 0, max)
}

/// Safely opens a regular file with `O_NONBLOCK` + `fstat` verification, seeks to `offset`,
/// and reads up to `max` bytes.
pub fn read_regular_file_range(path: &Path, offset: u64, max: usize) -> Result<Vec<u8>, String> {
    let mut f = open_regular_for_read(path, false)?;
    if offset > 0 {
        f.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let mut buf = Vec::new();
    f.take(max as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(buf)
}

/// Opens `path` with `O_NONBLOCK` (and optionally `O_NOFOLLOW`) and verifies via `fstat`
/// that the opened descriptor is a regular file (never a FIFO, socket, device, or directory).
pub fn open_regular_for_read(path: &Path, no_follow: bool) -> Result<std::fs::File, String> {
    #[cfg(unix)]
    let f = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut flags = libc::O_NONBLOCK | libc::O_CLOEXEC;
        if no_follow {
            flags |= libc::O_NOFOLLOW;
        }
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?
    };
    #[cfg(not(unix))]
    let f = {
        let _ = no_follow;
        std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?
    };
    let meta = f
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.is_dir() {
        return Err(format!("{} is a directory", path.display()));
    }
    if !meta.is_file() {
        return Err(format!("{} is a special file and cannot be read", path.display()));
    }
    Ok(f)
}

/// Resolves the canonical OS path of an already-opened Unix file descriptor (`F_GETPATH` on
/// macOS, `/proc/self/fd/<fd>` on Linux/Android) so security checks can bind directly to the
/// opened descriptor rather than a re-resolved mutable pathname.
#[cfg(unix)]
pub fn open_fd_canonical_path(fd: std::os::fd::RawFd) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CStr;
        use std::os::unix::ffi::OsStrExt;
        let mut buf = [0u8; libc::PATH_MAX as usize];
        if unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } == 0 {
            let cstr = unsafe { CStr::from_ptr(buf.as_ptr().cast()) };
            return Some(PathBuf::from(std::ffi::OsStr::from_bytes(cstr.to_bytes())));
        }
        None
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        let _ = fd;
        None
    }
}

/// Copies at most `max_bytes` from an already-opened, verified regular `File` into a private
/// immutable staging file inside `stage_dir` (deleting any partial copy on error).
pub fn stage_from_open_file_bounded(
    src: &mut std::fs::File,
    stage_dir: &Path,
    display_name: &str,
    max_bytes: u64,
) -> Result<(PathBuf, u64), String> {
    static STAGE_ATT_SEQ: AtomicU64 = AtomicU64::new(1);
    let meta = src
        .metadata()
        .map_err(|e| format!("unreadable ({e})"))?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "exceeds {} limit",
            superapp_core::fmt_file_size(max_bytes)
        ));
    }

    std::fs::create_dir_all(stage_dir).map_err(|e| format!("staging dir error: {e}"))?;
    let stage_meta = std::fs::symlink_metadata(stage_dir)
        .map_err(|e| format!("staging dir stat error: {e}"))?;
    if !stage_meta.file_type().is_dir() {
        return Err("staging directory is not a real directory".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(stage_dir, std::fs::Permissions::from_mode(0o700));
    }

    let safe_name: String = display_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    let seq = STAGE_ATT_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_path = stage_dir.join(format!(
        "att-{}-{}-{}",
        std::process::id(),
        seq,
        if safe_name.is_empty() {
            "attachment.bin"
        } else {
            &safe_name
        }
    ));

    #[cfg(unix)]
    let mut dst = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&stage_path)
            .map_err(|e| format!("stage create error: {e}"))?
    };
    #[cfg(not(unix))]
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stage_path)
        .map_err(|e| format!("stage create error: {e}"))?;

    let mut total: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    let copy_res: Result<u64, String> = (|| {
        loop {
            let n = src
                .read(&mut buf)
                .map_err(|e| format!("read error: {e}"))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > max_bytes {
                return Err(format!(
                    "exceeds {} limit",
                    superapp_core::fmt_file_size(max_bytes)
                ));
            }
            dst.write_all(&buf[..n])
                .map_err(|e| format!("stage write error: {e}"))?;
        }
        Ok(total)
    })();

    match copy_res {
        Ok(bytes_written) => Ok((stage_path, bytes_written)),
        Err(err) => {
            drop(dst);
            let _ = std::fs::remove_file(&stage_path);
            Err(err)
        }
    }
}

/// Safely opens `src_path` with `O_NONBLOCK` + `fstat` regular-file verification (refusing FIFOs,
/// `/dev/zero`, sockets, devices, and directories) and copies at most `max_bytes` into a private
/// immutable staging file inside `stage_dir` (deleting any partial copy on error).
pub fn stage_regular_file_bounded(
    src_path: &Path,
    stage_dir: &Path,
    display_name: &str,
    max_bytes: u64,
) -> Result<(PathBuf, u64), String> {
    let mut src = open_regular_for_read(src_path, false)?;
    stage_from_open_file_bounded(&mut src, stage_dir, display_name, max_bytes)
}

/// Pinned, verified, non-substitutable private staging directory on a specific filesystem device
/// (`st_dev`). All staged writes, directory copies, and identity claims occur strictly inside this
/// `0700` directory via FD-relative syscalls (`openat`, `mkdirat`, `renameat_excl`, `atomic_swap_at`,
/// `unlinkat`), eliminating public-directory `mkdirat`/`openat` races and public `unlinkat` races.
#[cfg(unix)]
struct TrustedStageRoot {
    root_fd: std::os::fd::OwnedFd,
    root_path: PathBuf,
    root_id: (u64, u64),
    base_fd: std::os::fd::OwnedFd,
    stage_name: std::ffi::CString,
}

#[cfg(unix)]
impl TrustedStageRoot {
    fn fd(&self) -> libc::c_int {
        std::os::fd::AsRawFd::as_raw_fd(&self.root_fd)
    }

    /// Confirms our staging root is still linked under `base_fd` with the exact same inode and
    /// private permissions (handles long-running sessions if an OS temp cleaner removes empty dirs).
    fn is_still_valid(&self) -> bool {
        use std::os::fd::AsRawFd;
        if fstatat_id(self.base_fd.as_raw_fd(), &self.stage_name) != Some(self.root_id) {
            return false;
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(self.root_fd.as_raw_fd(), &mut st) } != 0 {
            return false;
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR || st.st_nlink == 0 {
            return false;
        }
        #[cfg(not(target_os = "android"))]
        {
            let euid = unsafe { libc::geteuid() };
            if st.st_uid != euid || (st.st_mode & 0o7777) != 0o700 {
                return false;
            }
        }
        true
    }
}

#[cfg(unix)]
impl Drop for TrustedStageRoot {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // `AT_REMOVEDIR` ONLY removes an empty directory: any preserved conflict file inside
        // `root_path` survives `RealDisk` drop untouched!
        if fstatat_id(self.base_fd.as_raw_fd(), &self.stage_name) == Some(self.root_id) {
            unsafe {
                libc::unlinkat(
                    self.base_fd.as_raw_fd(),
                    self.stage_name.as_ptr(),
                    libc::AT_REMOVEDIR,
                );
            }
        }
    }
}

#[cfg(unix)]
fn fill_random_bytes(buf: &mut [u8]) {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn arc4random_buf(buf: *mut libc::c_void, nbytes: libc::size_t);
        }
        unsafe {
            arc4random_buf(buf.as_mut_ptr().cast(), buf.len());
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut filled = 0usize;
        while filled < buf.len() {
            let n = unsafe {
                libc::syscall(
                    libc::SYS_getrandom,
                    buf[filled..].as_mut_ptr(),
                    buf.len() - filled,
                    0 as libc::c_uint,
                )
            };
            if n > 0 {
                filled += n as usize;
                continue;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if filled < buf.len()
            && let Ok(mut urandom) = std::fs::File::open("/dev/urandom")
        {
            let _ = urandom.read_exact(&mut buf[filled..]);
            filled = buf.len();
        }
        if filled < buf.len() {
            static FALLBACK_SEQ: AtomicU64 = AtomicU64::new(1);
            let mut x = (std::process::id() as u64)
                ^ FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            for b in &mut buf[filled..] {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x as u8;
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        static FALLBACK_SEQ: AtomicU64 = AtomicU64::new(1);
        let mut x = (std::process::id() as u64)
            ^ FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for b in buf {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
    }
}

#[cfg(unix)]
fn random_hex(n_bytes: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut raw = vec![0u8; n_bytes];
    fill_random_bytes(&mut raw);
    let mut out = String::with_capacity(n_bytes * 2);
    for b in raw {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(unix)]
fn random_hex_64() -> String {
    random_hex(8)
}

#[cfg(unix)]
fn random_hex_128() -> String {
    random_hex(16)
}

/// Returns `true` ONLY when `fd` is an open directory containing zero entries other than `.` and `..`.
#[cfg(unix)]
fn dir_is_empty_fd(fd: libc::c_int) -> bool {
    let dup_fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return false;
    }
    let raw_dir = unsafe { libc::fdopendir(dup_fd) };
    if raw_dir.is_null() {
        unsafe {
            libc::close(dup_fd);
        }
        return false;
    }
    let dir = DirHandleGuard(raw_dir);
    unsafe {
        libc::rewinddir(dir.0);
    }
    loop {
        set_errno_zero();
        let ent = unsafe { libc::readdir(dir.0) };
        if ent.is_null() {
            let err = std::io::Error::last_os_error();
            return err.raw_os_error().unwrap_or(0) == 0;
        }
        let cname = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        let bytes = cname.to_bytes();
        if bytes != b"." && bytes != b".." {
            return false;
        }
    }
}

#[cfg(unix)]
struct ExcludedSource {
    canon_path: PathBuf,
    id: Option<(u64, u64)>,
}

#[cfg(unix)]
impl ExcludedSource {
    fn from_path(path: &Path) -> Self {
        use std::os::unix::fs::MetadataExt;
        let canon_path = std::fs::canonicalize(path).unwrap_or_else(|_| clean_path(path));
        let id = std::fs::symlink_metadata(&canon_path)
            .or_else(|_| std::fs::symlink_metadata(path))
            .ok()
            .map(|m| (m.dev(), m.ino()));
        Self { canon_path, id }
    }

    /// True if `candidate_canon` is equal to or descends from this source tree (checked both
    /// lexically and via `(dev, ino)` ancestor walk so symlinks/bind mounts cannot bypass it).
    fn contains(&self, candidate_canon: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        if candidate_canon.starts_with(&self.canon_path) {
            return true;
        }
        if let Some(excl_id) = self.id {
            let mut cur = Some(candidate_canon);
            while let Some(dir) = cur {
                if let Ok(m) = std::fs::symlink_metadata(dir)
                    && (m.dev(), m.ino()) == excl_id
                {
                    return true;
                }
                cur = dir.parent();
            }
        }
        false
    }
}

/// Discovers canonical ancestors of `target_parent` that reside on the exact same filesystem
/// (`st_dev == dst_dev`), ordered from the volume mount root downward (never including `/`).
/// Enables verified trusted staging on secondary/removable/USB/SD volumes and Android FUSE mounts.
#[cfg(unix)]
fn discover_same_dev_volume_ancestors(target_parent: &Path, dst_dev: u64) -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let Ok(canon) = std::fs::canonicalize(target_parent) else {
        return Vec::new();
    };
    let mut chain = Vec::new();
    let mut cur = Some(canon.as_path());
    while let Some(dir) = cur {
        if dir == Path::new("/") {
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(dir) else {
            break;
        };
        if !meta.is_dir() || meta.dev() != dst_dev {
            break;
        }
        chain.push(dir.to_path_buf());
        cur = dir.parent();
    }
    chain.reverse();
    chain
}

/// Opens a directory entry relative to `parent_fd` strictly with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`.
/// For intermediate traversal hops (`!require_readable`), uses `O_EXEC` (macOS) or `O_PATH` fallback
/// (Linux/Android) so execute-only `0711`/`0771` OS directories like Android `/data`, `/data/user/0`,
/// and `/storage/emulated` can be traversed and `fstat`-verified without requiring `readdir` access.
#[cfg(unix)]
fn openat_dir_nofollow(
    parent_fd: libc::c_int,
    c_seg: &std::ffi::CStr,
    require_readable: bool,
) -> libc::c_int {
    if require_readable {
        return unsafe {
            libc::openat(
                parent_fd,
                c_seg.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
    }
    #[cfg(target_os = "macos")]
    {
        const O_EXEC: libc::c_int = 0x4000_0000;
        let fd = unsafe {
            libc::openat(
                parent_fd,
                c_seg.as_ptr(),
                O_EXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            return fd;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINVAL) {
            return unsafe {
                libc::openat(
                    parent_fd,
                    c_seg.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
        }
        -1
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let fd = unsafe {
            libc::openat(
                parent_fd,
                c_seg.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            return fd;
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)) {
            return unsafe {
                libc::openat(
                    parent_fd,
                    c_seg.as_ptr(),
                    libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
        }
        -1
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        unsafe {
            libc::openat(
                parent_fd,
                c_seg.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        }
    }
}

/// Verifies Android app-internal directory ownership/mode (`st_uid == euid`, never world-writable,
/// and group-write permitted ONLY for the app's own private group `st_gid == egid`, matching
/// Android `ContextImpl.getFilesDir()` `0771` `u0_aNN:u0_aNN` semantics).
#[cfg(all(unix, any(target_os = "android", test)))]
fn android_internal_app_dir_mode_ok(
    uid: libc::uid_t,
    gid: libc::gid_t,
    euid: libc::uid_t,
    egid: libc::gid_t,
    mode: libc::mode_t,
) -> bool {
    uid == euid && (mode & 0o002) == 0 && ((mode & 0o020) == 0 || gid == egid)
}

/// Opens `candidate` by walking every canonical component from `/` strictly with
/// `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` (using search-only `O_EXEC`/`O_PATH` on intermediate
/// hops and `O_RDONLY` on the final base directory so `fsync(base_fd)` works) and verifying that
/// NO ancestor is substitutable by an untrusted writer.
#[cfg(unix)]
fn open_verified_trusted_base(candidate: &Path) -> Option<(std::os::fd::OwnedFd, PathBuf)> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let canon = std::fs::canonicalize(candidate).ok()?;
    let mut parts = Vec::new();
    let mut saw_root = false;
    for comp in canon.components() {
        match comp {
            std::path::Component::RootDir => saw_root = true,
            std::path::Component::Normal(seg) => parts.push(seg),
            _ => return None,
        }
    }
    if !saw_root || parts.is_empty() {
        return None;
    }

    let root_raw = open_dir_for_at_ops(c"/");
    if root_raw < 0 {
        return None;
    }
    let mut cur_fd = unsafe { OwnedFd::from_raw_fd(root_raw) };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(cur_fd.as_raw_fd(), &mut st) } != 0 {
        return None;
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR || st.st_uid != 0 || (st.st_mode & 0o022) != 0 {
        return None;
    }

    let euid = unsafe { libc::geteuid() };
    // On Android, ONLY app-sandboxed `/storage/<vol>/Android/data/dev.superapp.v2/...` (isolated
    // per-app by MediaProvider FUSE — unreachable even by other `MANAGE_EXTERNAL_STORAGE` apps!)
    // may bypass strict POSIX `0700` checks. Shared `/storage/emulated/0` or `/storage/XXXX-XXXX`
    // roots are NEVER accepted as trusted staging!
    #[cfg(target_os = "android")]
    let is_android_app_isolated_ext = (parts.len() >= 6
        && parts[0] == "storage"
        && parts[1] == "emulated"
        && parts[3] == "Android"
        && parts[4] == "data"
        && parts[5] == "dev.superapp.v2")
        || (parts.len() >= 5
            && parts[0] == "storage"
            && parts[1] != "emulated"
            && parts[2] == "Android"
            && parts[3] == "data"
            && parts[4] == "dev.superapp.v2");
    #[cfg(target_os = "android")]
    let is_android_internal_data_tree = (parts.len() >= 4
        && parts[0] == "data"
        && parts[1] == "user"
        && parts[3] == "dev.superapp.v2")
        || (parts.len() >= 3 && parts[0] == "data" && parts[1] == "data" && parts[2] == "dev.superapp.v2");

    let last_idx = parts.len() - 1;
    for (idx, seg) in parts.iter().enumerate() {
        let is_final = idx == last_idx;
        let c_seg = CString::new(seg.as_bytes()).ok()?;
        let next_raw = openat_dir_nofollow(cur_fd.as_raw_fd(), &c_seg, is_final);
        if next_raw < 0 {
            return None;
        }
        let next_fd = unsafe { OwnedFd::from_raw_fd(next_raw) };
        if unsafe { libc::fstat(next_fd.as_raw_fd(), &mut st) } != 0 {
            return None;
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            return None;
        }
        #[cfg(target_os = "android")]
        if is_android_app_isolated_ext {
            // `/storage` itself must be root-owned and non-group/world-writable; below it,
            // MediaProvider FUSE enforces app-sandbox isolation on `Android/data/dev.superapp.v2`
            // while synthesizing `0770`/`0771` group bits. Enforce zero symlinks (`O_NOFOLLOW`)
            // and reject any world-writable component (`0o002`).
            if idx == 0 && (st.st_uid != 0 || (st.st_mode & 0o022) != 0) {
                return None;
            }
            if (st.st_mode & 0o002) != 0 {
                return None;
            }
            cur_fd = next_fd;
            continue;
        }
        #[cfg(target_os = "android")]
        if is_android_internal_data_tree {
            // On Android, `/data`, `/data/user`, `/data/user/0`, and `/data/data` are OS-managed
            // `0711`/`0771` directories owned by `root` (0) or `system` (`AID_SYSTEM` = 1000) with
            // group `system`, never world-writable. Below them, the app's own directories
            // (`dev.superapp.v2`, `files`, `superapp_recovery`) are owned by `euid` with its
            // private sandbox group (`egid`), where `ContextImpl.getFilesDir()` sets `0771`.
            const AID_SYSTEM: libc::uid_t = 1000;
            let is_android_sys_prefix = (parts[1] == "user" && idx <= 2)
                || (parts[1] == "data" && idx <= 1);
            if is_android_sys_prefix && !is_final {
                let sys_owner = st.st_uid == 0 || st.st_uid == AID_SYSTEM;
                let group_write_ok =
                    (st.st_mode & 0o020) == 0 || st.st_gid == 0 || st.st_gid == AID_SYSTEM;
                if !sys_owner || !group_write_ok || (st.st_mode & 0o002) != 0 {
                    return None;
                }
                cur_fd = next_fd;
                continue;
            }
            if !is_android_sys_prefix {
                let egid = unsafe { libc::getegid() };
                if !android_internal_app_dir_mode_ok(
                    st.st_uid, st.st_gid, euid, egid, st.st_mode,
                ) {
                    return None;
                }
                cur_fd = next_fd;
                continue;
            }
        }
        let owner_trusted = st.st_uid == 0 || st.st_uid == euid;
        let not_gw_writable = (st.st_mode & 0o022) == 0;
        let root_sticky = st.st_uid == 0 && (st.st_mode & libc::S_ISVTX) != 0;
        if !((owner_trusted && not_gw_writable) || root_sticky) {
            return None;
        }
        cur_fd = next_fd;
    }

    // Final base directory must be writable by us and non-substitutable.
    #[cfg(target_os = "android")]
    if is_android_app_isolated_ext {
        return Some((cur_fd, canon));
    }
    #[cfg(target_os = "android")]
    if is_android_internal_data_tree {
        let egid = unsafe { libc::getegid() };
        if !android_internal_app_dir_mode_ok(st.st_uid, st.st_gid, euid, egid, st.st_mode) {
            return None;
        }
        return Some((cur_fd, canon));
    }
    let final_ok = (st.st_uid == euid && (st.st_mode & 0o022) == 0)
        || (st.st_uid == 0 && (st.st_mode & libc::S_ISVTX) != 0);
    if !final_ok {
        return None;
    }
    Some((cur_fd, canon))
}

/// True ONLY on filesystems that physically lack an app/owner-isolated same-device staging
/// directory: macOS FAT32/exFAT (`msdos`/`exfat` owned by `euid`, which have no Unix mode bits)
/// and Android `/storage/` FUSE (where `vold` bind-mounts `Android/data` on a different `st_dev`).
/// NEVER true for untrusted `0777` directories on APFS/HFS+/ext4/tmpfs!
#[cfg(unix)]
fn is_nondestructive_fallback_fs(dir_fd: libc::c_int, target_parent: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = target_parent;
        let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatfs(dir_fd, &mut sfs) } != 0 {
            return false;
        }
        let euid = unsafe { libc::geteuid() };
        if sfs.f_owner != euid {
            return false;
        }
        let fs_type = unsafe { std::ffi::CStr::from_ptr(sfs.f_fstypename.as_ptr()) }.to_bytes();
        matches!(fs_type, b"msdos" | b"exfat")
    }
    #[cfg(target_os = "android")]
    {
        let _ = dir_fd;
        std::fs::canonicalize(target_parent)
            .ok()
            .is_some_and(|c| c.starts_with("/storage/"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "android")))]
    {
        let _ = (dir_fd, target_parent);
        false
    }
}

#[cfg(target_os = "android")]
fn android_storage_volume_root(target_parent: &Path) -> Option<PathBuf> {
    let canon = std::fs::canonicalize(target_parent).ok()?;
    let mut parts = Vec::new();
    for comp in canon.components() {
        if let std::path::Component::Normal(seg) = comp {
            parts.push(seg);
        }
    }
    if parts.len() >= 3 && parts[0] == "storage" && parts[1] == "emulated" {
        let mut root = PathBuf::from("/storage/emulated");
        root.push(parts[2]);
        return Some(root);
    }
    if parts.len() >= 2 && parts[0] == "storage" && parts[1] != "emulated" {
        let mut root = PathBuf::from("/storage");
        root.push(parts[1]);
        return Some(root);
    }
    None
}

/// Preallocates space on `fd` up to `new_len` bytes before in-place overwrite so `ENOSPC` /
/// `EFBIG` / `EDQUOT` fail BEFORE any original byte is modified. Unsupported preallocate errors
/// (`EOPNOTSUPP`/`EINVAL`/`ENOSYS`) return `Ok(())` and rely on the durable backup + rollback.
#[cfg(unix)]
fn preallocate_for_in_place_write(
    fd: libc::c_int,
    old_len: u64,
    new_len: u64,
) -> std::io::Result<()> {
    if new_len <= old_len {
        return Ok(());
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let rc = unsafe { libc::posix_fallocate(fd, 0, new_len as libc::off_t) };
        if rc != 0 && !matches!(rc, libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS) {
            return Err(std::io::Error::from_raw_os_error(rc));
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let extra = (new_len - old_len) as libc::off_t;
        let mut store = libc::fstore_t {
            fst_flags: libc::F_ALLOCATECONTIG,
            fst_posmode: libc::F_PEOFPOSMODE,
            fst_offset: 0,
            fst_length: extra,
            fst_bytesalloc: 0,
        };
        let mut rc = unsafe { libc::fcntl(fd, libc::F_PREALLOCATE, &mut store) };
        if rc < 0 {
            store.fst_flags = libc::F_ALLOCATEALL;
            rc = unsafe { libc::fcntl(fd, libc::F_PREALLOCATE, &mut store) };
        }
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if matches!(
                err.raw_os_error(),
                Some(libc::ENOSPC) | Some(libc::EFBIG) | Some(libc::EDQUOT)
            ) {
                return Err(err);
            }
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        let _ = (fd, old_len, new_len);
        Ok(())
    }
}

#[cfg(unix)]
const MAX_IN_PLACE_BACKUP_BYTES: u64 = 16 * 1024 * 1024;

#[cfg(unix)]
fn fsync_dir_fd(fd: libc::c_int) -> std::io::Result<()> {
    if unsafe { libc::fsync(fd) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn sync_backup_dirs(backup_root: &TrustedStageRoot) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    fsync_dir_fd(backup_root.fd())?;
    fsync_dir_fd(backup_root.base_fd.as_raw_fd())
}

/// Creates (if absent) a private `0o700` recovery subdirectory inside a trust-verified `parent_dir`
/// via FD-relative `mkdirat`, then durably synchronizes `parent_dir` via `sync_parent` so the new
/// directory link survives power loss before any durable backup is written inside it.
/// Fails closed (returns `None`) if `parent_dir` fails trust verification, `mkdirat` fails, or
/// syncing `parent_dir` fails.
#[cfg(all(unix, any(target_os = "android", test)))]
fn create_and_sync_recovery_base_with_hook(
    parent_dir: &Path,
    child_name: &str,
    sync_parent: impl FnOnce(libc::c_int) -> std::io::Result<()>,
) -> Option<PathBuf> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;

    let (parent_fd, parent_canon) = open_verified_trusted_base(parent_dir)?;
    let c_child = CString::new(child_name.as_bytes()).ok()?;
    let rc = unsafe { libc::mkdirat(parent_fd.as_raw_fd(), c_child.as_ptr(), 0o700) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            return None;
        }
    }
    sync_parent(parent_fd.as_raw_fd()).ok()?;
    Some(parent_canon.join(child_name))
}

#[cfg(unix)]
struct InPlaceTarget<'a> {
    pfd: libc::c_int,
    c_name: &'a std::ffi::CStr,
    path: &'a Path,
    orig_id: (u64, u64),
}

#[cfg(unix)]
impl RealDisk {
    fn all_live_staging_roots(&self) -> Vec<Arc<TrustedStageRoot>> {
        let mut out: Vec<Arc<TrustedStageRoot>> = self
            .staging_roots
            .lock()
            .expect("staging_roots lock")
            .values()
            .cloned()
            .collect();
        if let Some(backup) = self
            .durable_backup_root
            .lock()
            .expect("durable_backup_root lock")
            .clone()
            && !out.iter().any(|r| r.root_id == backup.root_id)
        {
            out.push(backup);
        }
        out
    }

    /// Obtains a strictly durable, non-temp app/owner-isolated `TrustedStageRoot` (stored in its
    /// own dedicated cache separate from `staging_roots`) for cross-device byte-copy backups
    /// before non-isolated in-place overwrites. NEVER reuses temp staging roots and NEVER falls
    /// back to `$TMPDIR` or `/tmp` — fails closed if no durable isolated base is available!
    fn open_durable_backup_staging_root(&self) -> Result<Arc<TrustedStageRoot>, String> {
        use std::os::fd::AsRawFd;
        {
            let mut guard = self
                .durable_backup_root
                .lock()
                .expect("durable_backup_root lock");
            if let Some(existing) = guard.as_ref() {
                if existing.is_still_valid() {
                    return Ok(Arc::clone(existing));
                }
                *guard = None;
            }
        }

        let mut candidates = Vec::new();
        #[cfg(target_os = "android")]
        {
            // Prefer a Rust-owned `0700` directory directly under the app's private data dir
            // (with its verified parent app directory durably fsynced before any backup write!),
            // then `files` (also parent-synced), then vold-provisioned external app-isolated files.
            let pkg_root = Path::new("/data/user/0/dev.superapp.v2");
            if let Some(int_recovery) =
                create_and_sync_recovery_base_with_hook(pkg_root, "superapp_recovery", fsync_dir_fd)
            {
                candidates.push(int_recovery);
            }
            if let Some(int_files) =
                create_and_sync_recovery_base_with_hook(pkg_root, "files", fsync_dir_fd)
            {
                candidates.push(int_files);
            }
            candidates.push(self.home.join("Android/data/dev.superapp.v2/files"));
        }
        #[cfg(not(target_os = "android"))]
        {
            #[cfg(target_os = "macos")]
            candidates.push(self.home.join("Library/Application Support"));
            candidates.push(self.home.join(".local/share"));
            candidates.push(self.home.clone());
        }

        let temp_canon = std::fs::canonicalize(std::env::temp_dir()).ok();
        let slash_tmp_canon = std::fs::canonicalize("/tmp").ok();
        let var_tmp_canon = std::fs::canonicalize("/var/tmp").ok();
        let is_system_temp_dir = |canon: &Path| -> bool {
            #[cfg(not(test))]
            {
                temp_canon.as_deref().is_some_and(|t| canon.starts_with(t))
                    || slash_tmp_canon.as_deref().is_some_and(|t| canon.starts_with(t))
                    || var_tmp_canon.as_deref().is_some_and(|t| canon.starts_with(t))
            }
            #[cfg(test)]
            {
                temp_canon.as_deref() == Some(canon)
                    || slash_tmp_canon.as_deref() == Some(canon)
                    || var_tmp_canon.as_deref() == Some(canon)
            }
        };

        for cand in candidates {
            let Some((base_fd, base_canon)) = open_verified_trusted_base(&cand) else {
                continue;
            };
            if is_system_temp_dir(&base_canon) {
                continue;
            }
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(base_fd.as_raw_fd(), &mut st) } != 0 {
                continue;
            }
            let dev = st.st_dev as u64;
            if let Ok(root) =
                self.trusted_staging_root_from_candidates(&[base_canon], dev, None, false)
            {
                // Sync both the new durable backup directory and its parent directory link so the
                // backup root is reachable across power loss.
                if sync_backup_dirs(&root).is_err() {
                    continue;
                }
                let mut guard = self
                    .durable_backup_root
                    .lock()
                    .expect("durable_backup_root lock");
                if let Some(race_winner) = guard.as_ref()
                    && race_winner.is_still_valid()
                {
                    return Ok(Arc::clone(race_winner));
                }
                *guard = Some(Arc::clone(&root));
                return Ok(root);
            }
        }
        Err("no durable isolated backup directory is available for safe in-place overwrite".into())
    }

    /// Crash-safe FD-pinned in-place overwrite for non-isolated filesystems (macOS FAT32/exFAT &
    /// Android `/storage/` FUSE): reads the complete original bytes from the SAME verified pinned
    /// FD, durably syncs a recovery backup copy AND its directory chain into a strictly durable
    /// app-isolated root, preallocates space when growing, writes+truncates+syncs, rolls back to
    /// the exact original bytes on ANY error, and preserves & reports the backup path if rollback
    /// also fails.
    fn replace_file_in_place_with_hooks<S, W, R>(
        &self,
        target: InPlaceTarget<'_>,
        expected_original: Option<&[u8]>,
        bytes: &[u8],
        sync_dirs: S,
        write_payload: W,
        restore_payload: R,
    ) -> Result<(), String>
    where
        S: FnOnce(&TrustedStageRoot) -> std::io::Result<()>,
        W: FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
        R: FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
    {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::fs::MetadataExt;
        static BACKUP_SEQ: AtomicU64 = AtomicU64::new(1);
        let InPlaceTarget {
            pfd,
            c_name,
            path,
            orig_id,
        } = target;

        let fd = unsafe {
            libc::openat(
                pfd,
                c_name.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let e = std::io::Error::last_os_error();
            return Err(format!("{}: {e}", path.display()));
        }
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        let meta = f.metadata().map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.is_file() || (meta.dev(), meta.ino()) != orig_id {
            return Err("the file changed on disk since it was read".into());
        }
        if meta.len() > MAX_IN_PLACE_BACKUP_BYTES {
            return Err(format!(
                "refusing in-place overwrite of {} (exceeds {} MiB backup cap without atomic swap staging)",
                path.display(),
                MAX_IN_PLACE_BACKUP_BYTES / (1024 * 1024)
            ));
        }

        let mut original_bytes = Vec::new();
        (&mut f)
            .take(MAX_IN_PLACE_BACKUP_BYTES + 1)
            .read_to_end(&mut original_bytes)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if original_bytes.len() as u64 > MAX_IN_PLACE_BACKUP_BYTES {
            return Err(format!(
                "refusing in-place overwrite of {} (exceeds {} MiB backup cap without atomic swap staging)",
                path.display(),
                MAX_IN_PLACE_BACKUP_BYTES / (1024 * 1024)
            ));
        }
        if original_bytes == bytes {
            return Ok(());
        }
        if let Some(orig) = expected_original
            && original_bytes != orig
        {
            return Err("the file changed on disk since it was read".into());
        }

        // Durably persist complete original bytes in a strictly durable app/owner-isolated
        // directory AND require directory fsync of both backup_root and its parent BEFORE touching
        // a single byte of the user's file!
        let backup_root = self.open_durable_backup_staging_root()?;
        let backup_name = format!(
            "backup-{}-{}-{}-{}",
            orig_id.0,
            orig_id.1,
            BACKUP_SEQ.fetch_add(1, Ordering::Relaxed),
            random_hex_64()
        );
        let c_backup =
            CString::new(backup_name.as_bytes()).map_err(|_| "invalid backup name".to_string())?;
        let bfd = unsafe {
            libc::openat(
                backup_root.fd(),
                c_backup.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if bfd < 0 {
            return Err(format!(
                "could not create durable backup for {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        let mut backup_file = unsafe { std::fs::File::from_raw_fd(bfd) };
        let backup_res = backup_file
            .write_all(&original_bytes)
            .and_then(|()| backup_file.sync_all());
        drop(backup_file);
        if let Err(e) = backup_res {
            unsafe {
                libc::unlinkat(backup_root.fd(), c_backup.as_ptr(), 0);
            }
            return Err(format!(
                "could not persist durable backup for {}: {e}",
                path.display()
            ));
        }
        if let Err(e) = sync_dirs(&backup_root) {
            unsafe {
                libc::unlinkat(backup_root.fd(), c_backup.as_ptr(), 0);
            }
            return Err(format!(
                "could not sync durable backup directory for {}: {e}",
                path.display()
            ));
        }

        // Preallocate when extending so ENOSPC fails BEFORE any original byte changes.
        if let Err(e) = preallocate_for_in_place_write(
            f.as_raw_fd(),
            original_bytes.len() as u64,
            bytes.len() as u64,
        ) {
            unsafe {
                libc::unlinkat(backup_root.fd(), c_backup.as_ptr(), 0);
            }
            return Err(format!("{}: {e}", path.display()));
        }

        let write_res: std::io::Result<()> = (|| {
            f.seek(SeekFrom::Start(0))?;
            write_payload(&mut f, bytes)?;
            f.set_len(bytes.len() as u64)?;
            f.sync_all()
        })();
        match write_res {
            Ok(()) => {
                // Delete durable recovery copy ONLY after the new content is fully synced!
                unsafe {
                    libc::unlinkat(backup_root.fd(), c_backup.as_ptr(), 0);
                }
                Ok(())
            }
            Err(write_err) => {
                let restore_res: std::io::Result<()> = (|| {
                    f.seek(SeekFrom::Start(0))?;
                    restore_payload(&mut f, &original_bytes)?;
                    f.set_len(original_bytes.len() as u64)?;
                    f.sync_all()
                })();
                match restore_res {
                    Ok(()) => {
                        unsafe {
                            libc::unlinkat(backup_root.fd(), c_backup.as_ptr(), 0);
                        }
                        Err(format!(
                            "{}: {write_err} (original file restored)",
                            path.display()
                        ))
                    }
                    Err(restore_err) => {
                        let preserved_path = backup_root.root_path.join(&backup_name);
                        Err(format!(
                            "{}: {write_err} (rollback failed: {restore_err}; original file preserved at {})",
                            path.display(),
                            preserved_path.display()
                        ))
                    }
                }
            }
        }
    }

    fn allows_nondestructive_direct_fallback(
        &self,
        dir_fd: libc::c_int,
        target_parent: &Path,
    ) -> bool {
        #[cfg(test)]
        if self.force_non_isolated_fs_for_test {
            return true;
        }
        is_nondestructive_fallback_fs(dir_fd, target_parent)
    }

    fn cached_staging_root_ids(&self) -> Vec<(u64, u64)> {
        self.all_live_staging_roots()
            .into_iter()
            .map(|r| r.root_id)
            .collect()
    }

    /// Refuses copying, moving (including EXDEV copy+delete), trashing, or deleting any directory
    /// that contains a NON-EMPTY live staging/recovery/backup root (e.g. files parked by
    /// `FailedPreserved` or rollback failure) so preserved data can NEVER be omitted or deleted!
    fn refuse_if_contains_non_empty_staging_root(
        &self,
        path: &Path,
        verb: &str,
    ) -> Result<(), String> {
        let roots = self.all_live_staging_roots();
        if roots.is_empty() {
            return Ok(());
        }
        let excl = ExcludedSource::from_path(path);
        for root in roots {
            if root.is_still_valid()
                && excl.contains(&root.root_path)
                && !dir_is_empty_fd(root.fd())
            {
                return Err(format!(
                    "cannot {verb} {}: contains preserved recovery files at {}",
                    path.display(),
                    root.root_path.display()
                ));
            }
        }
        Ok(())
    }

    fn trusted_staging_candidates_for_target(&self, target_parent: &Path, dst_dev: u64) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let vol_ancestors = discover_same_dev_volume_ancestors(target_parent, dst_dev);
        #[cfg(target_os = "android")]
        {
            // Strictly app-isolated locations ONLY: app-sandboxed external files dir on
            // `/storage/emulated/<user>` or `/storage/<vol>` (when sharing `dst_dev`), our own
            // parent-synced `0700` internal recovery dir, and internal app files/temp dirs.
            let _ = vol_ancestors;
            if let Some(vol_root) = android_storage_volume_root(target_parent) {
                out.push(vol_root.join("Android/data/dev.superapp.v2/files"));
            }
            let pkg_root = Path::new("/data/user/0/dev.superapp.v2");
            if let Some(int_recovery) =
                create_and_sync_recovery_base_with_hook(pkg_root, "superapp_recovery", fsync_dir_fd)
            {
                out.push(int_recovery);
            }
            if let Some(int_files) =
                create_and_sync_recovery_base_with_hook(pkg_root, "files", fsync_dir_fd)
            {
                out.push(int_files);
            }
            out.push(std::env::temp_dir());
        }
        #[cfg(not(target_os = "android"))]
        {
            // Prefer durable, OS-non-purgeable private app-data directories on the user's volume
            // first (so preserved recovery objects never land in purgeable `$TMPDIR`), then system
            // temp/runtime dirs (also serving as clean alternates when copying `~` / `~/Library`),
            // and finally verified same-device ancestors from the target volume's mount root
            // downward (supporting external APFS/HFS+/ext4 volumes while preserving all trust checks!).
            #[cfg(target_os = "macos")]
            out.push(self.home.join("Library/Application Support"));
            out.push(self.home.join(".local/share"));
            out.push(self.home.join(".cache"));
            out.push(std::env::temp_dir());
            if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
                out.push(PathBuf::from(xdg));
            }
            out.push(PathBuf::from("/tmp"));
            out.push(self.home.clone());
            for anc in vol_ancestors {
                out.push(anc);
            }
        }
        out
    }

    fn trusted_staging_root_from_candidates(
        &self,
        candidates: &[PathBuf],
        dst_dev: u64,
        exclude_src: Option<&ExcludedSource>,
        allow_cache_write: bool,
    ) -> Result<Arc<TrustedStageRoot>, String> {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        let euid = unsafe { libc::geteuid() };
        let mut seen_bases: Vec<(u64, u64)> = Vec::new();
        for candidate in candidates {
            let Some((base_fd, base_canon)) = open_verified_trusted_base(candidate) else {
                continue;
            };
            let mut base_st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(base_fd.as_raw_fd(), &mut base_st) } != 0 {
                continue;
            }
            if base_st.st_dev as u64 != dst_dev {
                continue;
            }
            let base_id = (base_st.st_dev as u64, base_st.st_ino as u64);
            if seen_bases.contains(&base_id) {
                continue;
            }
            seen_bases.push(base_id);

            if exclude_src.is_some_and(|ex| ex.contains(&base_canon)) {
                continue;
            }

            for _ in 0..4 {
                let stage_name_str =
                    format!(".superapp-stage-{}-{}", std::process::id(), random_hex_128());
                let Ok(c_stage_name) = CString::new(stage_name_str.as_bytes()) else {
                    continue;
                };
                if unsafe {
                    libc::mkdirat(
                        base_fd.as_raw_fd(),
                        c_stage_name.as_ptr(),
                        0o700 as libc::mode_t,
                    )
                } != 0
                {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::AlreadyExists {
                        continue;
                    }
                    break;
                }
                let root_raw = unsafe {
                    libc::openat(
                        base_fd.as_raw_fd(),
                        c_stage_name.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if root_raw < 0 {
                    break;
                }
                let root_fd = unsafe { OwnedFd::from_raw_fd(root_raw) };
                let mut root_st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstat(root_fd.as_raw_fd(), &mut root_st) } != 0 {
                    break;
                }
                if (root_st.st_mode & libc::S_IFMT) != libc::S_IFDIR || root_st.st_dev as u64 != dst_dev
                {
                    break;
                }
                #[cfg(not(target_os = "android"))]
                if root_st.st_uid != euid || (root_st.st_mode & 0o7777) != 0o700 {
                    break;
                }
                #[cfg(target_os = "android")]
                let _ = euid;
                let root_id = (root_st.st_dev as u64, root_st.st_ino as u64);
                if fstatat_id(base_fd.as_raw_fd(), &c_stage_name) != Some(root_id) {
                    break;
                }
                // Verify the newly created staging root is strictly empty before pinning it;
                // never touch or sweep a directory that could contain pre-existing entries.
                if !dir_is_empty_fd(root_fd.as_raw_fd()) {
                    break;
                }
                let created = Arc::new(TrustedStageRoot {
                    root_fd,
                    root_path: base_canon.join(&stage_name_str),
                    root_id,
                    base_fd,
                    stage_name: c_stage_name,
                });
                if allow_cache_write {
                    let mut guard = self.staging_roots.lock().expect("staging_roots lock");
                    if let Some(race_winner) = guard.get(&dst_dev)
                        && race_winner.is_still_valid()
                        && !exclude_src.is_some_and(|ex| ex.contains(&race_winner.root_path))
                    {
                        return Ok(Arc::clone(race_winner));
                    }
                    if !guard.get(&dst_dev).is_some_and(|r| r.is_still_valid()) {
                        guard.insert(dst_dev, Arc::clone(&created));
                    }
                }
                return Ok(created);
            }
        }

        Err("no trusted private staging directory is available on destination filesystem".into())
    }

    /// Returns a pinned, verified `TrustedStageRoot` on `dst_dev` that is guaranteed NOT to reside
    /// inside `exclude_src` (preventing self-recursive copies!). Searches durable app-data dirs,
    /// system temp/runtime dirs, and verified same-device ancestors of `target_parent` from the
    /// volume mount root downward; fails closed if no trusted staging root exists on `dst_dev`.
    fn trusted_staging_root_for_dev(
        &self,
        dst_dev: u64,
        target_parent: &Path,
        exclude_src: Option<&ExcludedSource>,
    ) -> Result<Arc<TrustedStageRoot>, String> {
        #[cfg(test)]
        if self.force_non_isolated_fs_for_test {
            return Err(
                "no trusted private staging directory is available on destination filesystem".into(),
            );
        }
        let mut has_valid_cached = false;
        {
            let mut guard = self.staging_roots.lock().expect("staging_roots lock");
            if let Some(existing) = guard.get(&dst_dev) {
                if existing.is_still_valid() {
                    if !exclude_src.is_some_and(|ex| ex.contains(&existing.root_path)) {
                        return Ok(Arc::clone(existing));
                    }
                    // Cached durable staging root sits inside this copy's source tree; spin up an
                    // ephemeral alternate outside `exclude_src` without clobbering the durable entry.
                    has_valid_cached = true;
                } else {
                    guard.remove(&dst_dev);
                }
            }
        }

        let candidates = self.trusted_staging_candidates_for_target(target_parent, dst_dev);
        self.trusted_staging_root_from_candidates(
            &candidates,
            dst_dev,
            exclude_src,
            !has_valid_cached,
        )
    }

    fn replace_file_pinned(
        &self,
        path: &Path,
        expected_original: Option<&[u8]>,
        bytes: &[u8],
        create_only: bool,
    ) -> Result<(), String> {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
        let file_name = path
            .file_name()
            .ok_or_else(|| format!("{} has no filename", path.display()))?;
        let c_parent = CString::new(parent.as_os_str().as_bytes())
            .map_err(|_| format!("invalid NUL byte in path {}", parent.display()))?;
        let c_name = CString::new(file_name.as_bytes())
            .map_err(|_| format!("invalid NUL byte in path {}", path.display()))?;

        // Pin parent directory descriptor so intermediate parent symlinks cannot be swapped mid-write.
        let parent_raw = open_dir_for_at_ops(&c_parent);
        if parent_raw < 0 {
            let e = std::io::Error::last_os_error();
            return Err(format!("parent directory {}: {e}", parent.display()));
        }
        let parent_fd = unsafe { OwnedFd::from_raw_fd(parent_raw) };
        let pfd = parent_fd.as_raw_fd();
        let mut parent_st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(pfd, &mut parent_st) } != 0 {
            return Err(format!(
                "parent directory {}: {}",
                parent.display(),
                std::io::Error::last_os_error()
            ));
        }

        let stage_root = match self.trusted_staging_root_for_dev(parent_st.st_dev as u64, parent, None) {
            Ok(root) => Some(root),
            Err(err) => {
                if self.allows_nondestructive_direct_fallback(pfd, parent) {
                    None
                } else {
                    return Err(err);
                }
            }
        };

        // Determine target state without following symlinks.
        let orig_info: Option<((u64, u64), libc::c_uint)> = if create_only {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstatat(pfd, c_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0
            {
                return Err(format!("{} already exists", path.display()));
            }
            None
        } else {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let existed =
                unsafe { libc::fstatat(pfd, c_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) }
                    == 0;
            if existed {
                let ftype = st.st_mode & libc::S_IFMT;
                if ftype == libc::S_IFLNK {
                    return Err(format!(
                        "refusing to write through symbolic link {}",
                        path.display()
                    ));
                }
                if ftype == libc::S_IFDIR {
                    return Err(format!("{} is a directory", path.display()));
                }
                if ftype != libc::S_IFREG {
                    return Err(format!("{} is not a regular file", path.display()));
                }
                if (st.st_mode & 0o222) == 0 {
                    return Err(format!("{} is read-only", path.display()));
                }
                let orig_id = (st.st_dev as u64, st.st_ino as u64);
                if stage_root.is_some()
                    && let Some(orig) = expected_original
                {
                    let rfd = unsafe {
                        libc::openat(
                            pfd,
                            c_name.as_ptr(),
                            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        )
                    };
                    if rfd < 0 {
                        let e = std::io::Error::last_os_error();
                        return Err(format!("{}: {e}", path.display()));
                    }
                    let rf = unsafe { std::fs::File::from_raw_fd(rfd) };
                    let rmeta = rf.metadata().map_err(|e| format!("{}: {e}", path.display()))?;
                    if !rmeta.is_file() || (rmeta.dev(), rmeta.ino()) != orig_id {
                        return Err("the file changed on disk since it was read".into());
                    }
                    let mut current = Vec::new();
                    rf.take(orig.len().max(bytes.len()).saturating_add(1) as u64)
                        .read_to_end(&mut current)
                        .map_err(|e| format!("{}: {e}", path.display()))?;
                    if current == bytes {
                        return Ok(());
                    }
                    if current != orig {
                        return Err("the file changed on disk since it was read".into());
                    }
                }
                Some((orig_id, (st.st_mode & 0o7777) as libc::c_uint))
            } else {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(format!("{}: {e}", path.display()));
                }
                if expected_original.is_some() {
                    return Err("the file changed on disk since it was read".into());
                }
                None
            }
        };

        // Non-isolated filesystem fallback (STRICTLY macOS FAT32/exFAT and Android `/storage/`
        // FUSE where `Android/data` is bind-mounted on a different `st_dev`):
        // - Create/new file: direct `O_CREAT|O_EXCL|O_NOFOLLOW` with ZERO public `unlinkat`.
        // - Overwrite existing regular file: FD-pinned `O_RDWR|O_NONBLOCK|O_NOFOLLOW` verifying
        //   exact `(dev, ino)` and `expected_original` on the SAME open FD before in-place write +
        //   `set_len` + `sync_all` — ZERO public temp files, ZERO `unlinkat`, ZERO symlink follow!
        let Some(stage_root) = stage_root else {
            return match orig_info {
                None => {
                    let fd = unsafe {
                        libc::openat(
                            pfd,
                            c_name.as_ptr(),
                            libc::O_WRONLY
                                | libc::O_CREAT
                                | libc::O_EXCL
                                | libc::O_NOFOLLOW
                                | libc::O_CLOEXEC,
                            0o644 as libc::c_uint,
                        )
                    };
                    if fd < 0 {
                        let e = std::io::Error::last_os_error();
                        return if e.kind() == std::io::ErrorKind::AlreadyExists {
                            Err(format!("{} already exists", path.display()))
                        } else {
                            Err(format!("{}: {e}", path.display()))
                        };
                    }
                    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
                    f.write_all(bytes)
                        .and_then(|()| f.sync_all())
                        .map_err(|e| format!("{}: {e} (partial file may remain)", path.display()))
                }
                Some((orig_id, _)) => self.replace_file_in_place_with_hooks(
                    InPlaceTarget {
                        pfd,
                        c_name: &c_name,
                        path,
                        orig_id,
                    },
                    expected_original,
                    bytes,
                    sync_backup_dirs,
                    |file, data| file.write_all(data),
                    |file, orig| file.write_all(orig),
                ),
            };
        };
        let sroot_fd = stage_root.fd();

        // Stage the complete file inside our pinned private `0700` `TrustedStageRoot` (NEVER inside
        // the public destination directory — zero public temp names, zero public `unlinkat`!).
        let stage_mode = orig_info.map_or(0o644 as libc::c_uint, |(_, m)| m);
        let stage_name = format!(
            "write-{}-{}",
            STAGE_SEQ.fetch_add(1, Ordering::Relaxed),
            random_hex_64()
        );
        let c_stage = CString::new(stage_name.as_bytes()).map_err(|_| "invalid stage name".to_string())?;
        let sfd = unsafe {
            libc::openat(
                sroot_fd,
                c_stage.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                stage_mode,
            )
        };
        if sfd < 0 {
            return Err(format!("{}: {}", path.display(), std::io::Error::last_os_error()));
        }
        let mut stage_file = unsafe { std::fs::File::from_raw_fd(sfd) };
        let stage_id = (|| -> Result<(u64, u64), String> {
            unsafe {
                let _ = libc::fchmod(stage_file.as_raw_fd(), stage_mode as libc::mode_t);
            }
            stage_file
                .write_all(bytes)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            stage_file
                .sync_all()
                .map_err(|e| format!("{}: {e}", path.display()))?;
            stage_file
                .metadata()
                .map(|m| (m.dev(), m.ino()))
                .map_err(|e| format!("{}: {e}", path.display()))
        })();
        drop(stage_file);
        let stage_id = match stage_id {
            Ok(id) => id,
            Err(err) => {
                unsafe {
                    libc::unlinkat(sroot_fd, c_stage.as_ptr(), 0);
                }
                return Err(err);
            }
        };

        // Exclusive create-or-new-file publication via FD-relative cross-dir `renameat_excl`.
        // On failure, unlinks strictly our own file inside private `sroot_fd`!
        let Some((expected_id, _)) = orig_info else {
            return match renameat_excl(sroot_fd, &c_stage, pfd, &c_name) {
                Ok(()) => Ok(()),
                Err(e) => {
                    unsafe {
                        libc::unlinkat(sroot_fd, c_stage.as_ptr(), 0);
                    }
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        Err(format!("{} already exists", path.display()))
                    } else {
                        Err(format!("{}: {e}", path.display()))
                    }
                }
            };
        };

        // Existing regular-file replacement: cross-directory FD-relative atomic exchange between
        // our private `sroot_fd` and pinned `pfd`! The displaced target lands inside our private
        // `sroot_fd` where no external writer can substitute it before verification & unlink.
        match atomic_swap_at(sroot_fd, &c_stage, pfd, &c_name) {
            Ok(()) => {
                let mut st_old: libc::stat = unsafe { std::mem::zeroed() };
                let matched = unsafe {
                    libc::fstatat(sroot_fd, c_stage.as_ptr(), &mut st_old, libc::AT_SYMLINK_NOFOLLOW)
                } == 0
                    && (st_old.st_mode & libc::S_IFMT) == libc::S_IFREG
                    && (st_old.st_dev as u64, st_old.st_ino as u64) == expected_id;
                if matched {
                    unsafe {
                        libc::unlinkat(sroot_fd, c_stage.as_ptr(), 0);
                    }
                    return Ok(());
                }
                // Target changed concurrently before our swap; the displaced foreign object is
                // safely isolated inside `sroot_fd/c_stage`. Roll back ONLY when `pfd/c_name` still
                // holds `stage_id`, and unlink `sroot_fd/c_stage` ONLY when post-rollback
                // `sroot_fd/c_stage` is verified to be our exact `stage_id`!
                if fstatat_id(pfd, &c_name) == Some(stage_id)
                    && atomic_swap_at(sroot_fd, &c_stage, pfd, &c_name).is_ok()
                    && fstatat_id(sroot_fd, &c_stage) == Some(stage_id)
                {
                    unsafe {
                        libc::unlinkat(sroot_fd, c_stage.as_ptr(), 0);
                    }
                    return Err("the file changed on disk before commit".into());
                }
                Err(format!(
                    "target changed concurrently during commit; displaced file preserved at {}",
                    stage_root.root_path.join(&stage_name).display()
                ))
            }
            #[allow(unreachable_patterns)]
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP) | Some(libc::ENOTSUP)
                ) =>
            {
                // Filesystems without atomic exchange (e.g. Android MediaProvider FUSE):
                // Atomically claim `pfd/c_name` into private `sroot_fd` via FD-relative
                // `renameat_excl`, verify exact `(dev, ino)` inside `sroot_fd`, publish `c_stage`
                // via FD-relative `renameat_excl`, and unlink strictly inside private `sroot_fd`.
                let claim_name = format!(
                    "claim-{}-{}",
                    STAGE_SEQ.fetch_add(1, Ordering::Relaxed),
                    random_hex_64()
                );
                let c_claim = CString::new(claim_name.as_bytes())
                    .map_err(|_| "invalid claim name".to_string())?;
                if let Err(ce) = renameat_excl(pfd, &c_name, sroot_fd, &c_claim) {
                    unsafe {
                        libc::unlinkat(sroot_fd, c_stage.as_ptr(), 0);
                    }
                    return Err(format!("{}: {ce}", path.display()));
                }
                let mut st_claimed: libc::stat = unsafe { std::mem::zeroed() };
                let claim_matched = unsafe {
                    libc::fstatat(
                        sroot_fd,
                        c_claim.as_ptr(),
                        &mut st_claimed,
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                } == 0
                    && (st_claimed.st_mode & libc::S_IFMT) == libc::S_IFREG
                    && (st_claimed.st_dev as u64, st_claimed.st_ino as u64) == expected_id;
                if !claim_matched {
                    unsafe {
                        libc::unlinkat(sroot_fd, c_stage.as_ptr(), 0);
                    }
                    return match renameat_excl(sroot_fd, &c_claim, pfd, &c_name) {
                        Ok(()) => Err("the file changed on disk before commit".into()),
                        Err(_) => Err(format!(
                            "the file changed on disk before commit; displaced file preserved at {}",
                            stage_root.root_path.join(&claim_name).display()
                        )),
                    };
                }
                match renameat_excl(sroot_fd, &c_stage, pfd, &c_name) {
                    Ok(()) => {
                        unsafe {
                            libc::unlinkat(sroot_fd, c_claim.as_ptr(), 0);
                        }
                        Ok(())
                    }
                    Err(re) => {
                        unsafe {
                            libc::unlinkat(sroot_fd, c_stage.as_ptr(), 0);
                        }
                        match renameat_excl(sroot_fd, &c_claim, pfd, &c_name) {
                            Ok(()) => Err(format!("{}: {re}", path.display())),
                            Err(_) => Err(format!(
                                "{}: {re} (original file preserved at {})",
                                path.display(),
                                stage_root.root_path.join(&claim_name).display()
                            )),
                        }
                    }
                }
            }
            Err(e) => {
                unsafe {
                    libc::unlinkat(sroot_fd, c_stage.as_ptr(), 0);
                }
                Err(format!("{}: {e}", path.display()))
            }
        }
    }

    /// Atomically claims `path` off its live pathname into an isolated `0700` subdirectory inside
    /// our trusted same-device `TrustedStageRoot` via FD-relative `renameat_excl`, verifies exact
    /// `(dev, ino)` inside the private claim dir, and restores via pinned FDs on mismatch.
    fn claim_for_id(&self, path: &Path, expected_id: FileId) -> Result<ClaimedEntry, IdOpError> {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::ffi::OsStrExt;
        static CLAIM_SEQ: AtomicU64 = AtomicU64::new(1);

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| IdOpError::Failed(format!("{} has no parent directory", path.display())))?;
        let name = path
            .file_name()
            .ok_or_else(|| IdOpError::Failed(format!("{} has no filename", path.display())))?;
        let c_parent = CString::new(parent.as_os_str().as_bytes())
            .map_err(|_| IdOpError::Failed(format!("invalid NUL byte in path {}", parent.display())))?;
        let c_orig_name = CString::new(name.as_bytes())
            .map_err(|_| IdOpError::Failed(format!("invalid NUL byte in path {}", path.display())))?;

        let parent_raw = open_dir_for_at_ops(&c_parent);
        if parent_raw < 0 {
            let e = std::io::Error::last_os_error();
            return if e.kind() == std::io::ErrorKind::NotFound {
                Err(IdOpError::Failed("is no longer there".into()))
            } else {
                Err(IdOpError::Failed(format!("{}: {e}", path.display())))
            };
        }
        let orig_parent_fd = unsafe { OwnedFd::from_raw_fd(parent_raw) };
        let mut pst: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(orig_parent_fd.as_raw_fd(), &mut pst) } != 0 {
            return Err(IdOpError::Failed(format!(
                "{}: {}",
                path.display(),
                std::io::Error::last_os_error()
            )));
        }

        let stage_root = self
            .trusted_staging_root_for_dev(pst.st_dev as u64, parent, None)
            .map_err(|_| {
                IdOpError::Failed(
                    "safe identity-verified undo is unavailable on this filesystem (no isolated staging directory)"
                        .into(),
                )
            })?;
        let claim_dir_name = format!(
            "claim-{}-{}",
            CLAIM_SEQ.fetch_add(1, Ordering::Relaxed),
            random_hex_64()
        );
        let c_claim_dir_name = CString::new(claim_dir_name.as_bytes())
            .map_err(|_| IdOpError::Failed("invalid claim dir name".into()))?;
        if unsafe {
            libc::mkdirat(
                stage_root.fd(),
                c_claim_dir_name.as_ptr(),
                0o700 as libc::mode_t,
            )
        } != 0
        {
            return Err(IdOpError::Failed(format!(
                "{}: {}",
                path.display(),
                std::io::Error::last_os_error()
            )));
        }
        let claim_raw = unsafe {
            libc::openat(
                stage_root.fd(),
                c_claim_dir_name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if claim_raw < 0 {
            let e = std::io::Error::last_os_error();
            unsafe {
                libc::unlinkat(stage_root.fd(), c_claim_dir_name.as_ptr(), libc::AT_REMOVEDIR);
            }
            return Err(IdOpError::Failed(format!("{}: {e}", path.display())));
        }
        let claim_dir_fd = unsafe { OwnedFd::from_raw_fd(claim_raw) };
        if !dir_is_empty_fd(claim_dir_fd.as_raw_fd()) {
            return Err(IdOpError::Failed("claim directory is unexpectedly non-empty".into()));
        }

        if let Err(e) = renameat_excl(
            orig_parent_fd.as_raw_fd(),
            &c_orig_name,
            claim_dir_fd.as_raw_fd(),
            &c_orig_name,
        ) {
            drop(claim_dir_fd);
            unsafe {
                libc::unlinkat(stage_root.fd(), c_claim_dir_name.as_ptr(), libc::AT_REMOVEDIR);
            }
            return if e.kind() == std::io::ErrorKind::NotFound {
                Err(IdOpError::Failed("is no longer there".into()))
            } else {
                Err(IdOpError::Failed(format!("{}: {e}", path.display())))
            };
        }

        let claimed_path = stage_root.root_path.join(&claim_dir_name).join(name);
        let claimed = ClaimedEntry {
            stage_root,
            orig_parent_fd,
            c_orig_name,
            claim_dir_fd,
            c_claim_dir_name,
            claimed_path,
        };
        if fstatat_id(claimed.claim_dir_fd.as_raw_fd(), &claimed.c_orig_name)
            != Some((expected_id.dev, expected_id.ino))
        {
            return match claimed.restore() {
                Ok(()) => Err(IdOpError::Failed("was replaced by a different object".into())),
                Err(preserved_path) => Err(IdOpError::FailedPreserved {
                    reason: "was replaced by a different object".into(),
                    preserved_path,
                }),
            };
        }
        Ok(claimed)
    }

    /// Copies `from` (regular file, symlink, or directory tree) into our pinned trusted private
    /// `0700` staging root on `to`'s filesystem using 100% FD-relative traversal, then atomically
    /// publishes onto pinned `dst_pfd` via FD-relative `renameat_excl`. On any error, cancellation,
    /// or destination collision, sweeps ONLY our staged entry via FD-relative `remove_subtree_at`
    /// strictly inside the trusted staging root — never touching `to` or resolving public names!
    fn copy_via_private_staging(
        &self,
        from: &Path,
        to: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), String> {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::ffi::OsStrExt;
        static COPY_STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

        check_cancelled(cancel).map_err(|e| format!("{}: {e}", from.display()))?;
        let from_parent = from
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("/"));
        let from_name = from
            .file_name()
            .ok_or_else(|| format!("{}: source has no filename", from.display()))?;
        let to_parent = to
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("/"));
        let to_name = to
            .file_name()
            .ok_or_else(|| format!("{}: destination has no filename", to.display()))?;

        let c_fp = CString::new(from_parent.as_os_str().as_bytes())
            .map_err(|e| format!("{}: {e}", from.display()))?;
        let c_fn = CString::new(from_name.as_bytes())
            .map_err(|e| format!("{}: {e}", from.display()))?;
        let c_tp = CString::new(to_parent.as_os_str().as_bytes())
            .map_err(|e| format!("{}: {e}", to.display()))?;
        let c_tn = CString::new(to_name.as_bytes())
            .map_err(|e| format!("{}: {e}", to.display()))?;

        let src_pfd = unsafe {
            libc::open(
                c_fp.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if src_pfd < 0 {
            return Err(format!("{}: {}", from.display(), std::io::Error::last_os_error()));
        }
        let src_parent_guard = unsafe { OwnedFd::from_raw_fd(src_pfd) };

        let dst_pfd = open_dir_for_at_ops(&c_tp);
        if dst_pfd < 0 {
            return Err(format!("{}: {}", to.display(), std::io::Error::last_os_error()));
        }
        let dst_parent_guard = unsafe { OwnedFd::from_raw_fd(dst_pfd) };
        let mut dst_st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(dst_parent_guard.as_raw_fd(), &mut dst_st) } != 0 {
            return Err(format!("{}: {}", to.display(), std::io::Error::last_os_error()));
        }

        let exclude_src = std::fs::symlink_metadata(from)
            .ok()
            .filter(|m| m.is_dir())
            .map(|_| ExcludedSource::from_path(from));
        let cached_stage_ids = self.cached_staging_root_ids();

        match self.trusted_staging_root_for_dev(
            dst_st.st_dev as u64,
            to_parent,
            exclude_src.as_ref(),
        ) {
            Ok(stage_root) => {
                let stage_entry_name = format!(
                    "copy-{}-{}",
                    COPY_STAGE_SEQ.fetch_add(1, Ordering::Relaxed),
                    random_hex_64()
                );
                let c_stage_entry = CString::new(stage_entry_name.as_bytes())
                    .map_err(|_| "bad stage name".to_string())?;

                // `active_stage_ids` tracks ONLY this copy's own staging root & newly created
                // staged output root; `cached_stage_ids` are checked for emptiness at traversal
                // time and FAIL CLOSED if any non-empty preserved recovery root is encountered!
                let mut ctx = CopyTreeCtx {
                    active_stage_ids: vec![stage_root.root_id],
                    cached_stage_ids: cached_stage_ids
                        .into_iter()
                        .filter(|id| *id != stage_root.root_id)
                        .collect(),
                    cancel,
                };

                if let Err(e) = copy_tree_at(
                    src_parent_guard.as_raw_fd(),
                    &c_fn,
                    stage_root.fd(),
                    &c_stage_entry,
                    &mut ctx,
                    0,
                ) {
                    remove_subtree_at(stage_root.fd(), &c_stage_entry);
                    return Err(format!("{}: {e}", from.display()));
                }

                // Publish strictly via pinned FDs (`stage_root.fd()` -> `dst_parent_guard.as_raw_fd()`):
                // immune to `to_parent` reparenting or symlink replacement during a long copy!
                match renameat_excl(
                    stage_root.fd(),
                    &c_stage_entry,
                    dst_parent_guard.as_raw_fd(),
                    &c_tn,
                ) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        remove_subtree_at(stage_root.fd(), &c_stage_entry);
                        if e.kind() == std::io::ErrorKind::AlreadyExists {
                            Err(format!("{} is already there", to.display()))
                        } else {
                            Err(format!("{}: {e}", to.display()))
                        }
                    }
                }
            }
            Err(stage_err) => {
                if !self.allows_nondestructive_direct_fallback(
                    dst_parent_guard.as_raw_fd(),
                    to_parent,
                ) {
                    return Err(stage_err);
                }
                // Non-isolated filesystem fallback (macOS FAT32/exFAT & Android `/storage/` FUSE):
                // Direct FD-relative exclusive creation (`O_CREAT|O_EXCL|O_NOFOLLOW`, `mkdirat` +
                // `dir_is_empty_fd`) with ZERO destructive cleanup (`unlinkat`/`remove_subtree_at`)
                // on error or cancel — impossible to delete a foreign file or substituted dir!
                let mut ctx = CopyTreeCtx {
                    active_stage_ids: Vec::new(),
                    cached_stage_ids,
                    cancel,
                };
                copy_tree_at(
                    src_parent_guard.as_raw_fd(),
                    &c_fn,
                    dst_parent_guard.as_raw_fd(),
                    &c_tn,
                    &mut ctx,
                    0,
                )
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        format!("{} is already there", to.display())
                    } else {
                        format!(
                            "{}: {e} (partial copy may remain at {})",
                            from.display(),
                            to.display()
                        )
                    }
                })
            }
        }
    }
}

/// Opens a directory descriptor strictly for `*at` / `fstat` operations without requiring
/// `readdir` read permission (uses `O_SEARCH` on macOS and `O_PATH` fallback on Linux/Android so
/// execute-only / macOS TCC-restricted directories like `~/.Trash` can still be pinned safely!).
#[cfg(unix)]
fn open_dir_for_at_ops(c_path: &std::ffi::CStr) -> libc::c_int {
    #[cfg(target_os = "macos")]
    {
        const O_EXEC: libc::c_int = 0x4000_0000;
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                O_EXEC | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            return fd;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINVAL) {
            return unsafe {
                libc::open(
                    c_path.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
        }
        -1
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            return fd;
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)) {
            return unsafe {
                libc::open(
                    c_path.as_ptr(),
                    libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
        }
        -1
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        }
    }
}

/// Cross-directory FD-relative atomic exclusive rename (never overwrites existing destination).
#[cfg(unix)]
fn renameat_excl(
    from_pfd: libc::c_int,
    c_from: &std::ffi::CStr,
    to_pfd: libc::c_int,
    c_to: &std::ffi::CStr,
) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        const RENAME_EXCL: libc::c_uint = 0x0000_0004;
        unsafe extern "C" {
            fn renameatx_np(
                fromfd: libc::c_int,
                from: *const libc::c_char,
                tofd: libc::c_int,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }
        if unsafe { renameatx_np(from_pfd, c_from.as_ptr(), to_pfd, c_to.as_ptr(), RENAME_EXCL) }
            == 0
        {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        const RENAME_NOREPLACE: libc::c_uint = 1;
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                from_pfd,
                c_from.as_ptr(),
                to_pfd,
                c_to.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
        ) {
            let mut src_st: libc::stat = unsafe { std::mem::zeroed() };
            let mut dst_st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::fstatat(
                    from_pfd,
                    c_from.as_ptr(),
                    &mut src_st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } == 0
                && unsafe { libc::fstat(to_pfd, &mut dst_st) } == 0
                && src_st.st_dev != dst_st.st_dev
            {
                return Err(std::io::Error::from_raw_os_error(libc::EXDEV));
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "atomic no-overwrite rename is not supported on this filesystem",
            ));
        }
        Err(err)
    }
    #[cfg(not(any(target_os = "macos", target_os = "android", target_os = "linux")))]
    {
        let _ = (from_pfd, c_from, to_pfd, c_to);
        Err(std::io::Error::from_raw_os_error(libc::ENOSYS))
    }
}

/// Cross-directory FD-relative atomic entry swap (`RENAME_SWAP` on macOS, `RENAME_EXCHANGE` on Linux).
#[cfg(unix)]
fn atomic_swap_at(
    from_pfd: libc::c_int,
    c_a: &std::ffi::CStr,
    to_pfd: libc::c_int,
    c_b: &std::ffi::CStr,
) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        const RENAME_SWAP: libc::c_uint = 0x0000_0002;
        unsafe extern "C" {
            fn renameatx_np(
                fromfd: libc::c_int,
                from: *const libc::c_char,
                tofd: libc::c_int,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }
        if unsafe { renameatx_np(from_pfd, c_a.as_ptr(), to_pfd, c_b.as_ptr(), RENAME_SWAP) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        const RENAME_EXCHANGE: libc::c_uint = 2;
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                from_pfd,
                c_a.as_ptr(),
                to_pfd,
                c_b.as_ptr(),
                RENAME_EXCHANGE,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "android", target_os = "linux")))]
    {
        let _ = (from_pfd, c_a, to_pfd, c_b);
        Err(std::io::Error::from_raw_os_error(libc::ENOSYS))
    }
}

/// Private isolated directory inside our pinned `TrustedStageRoot` holding a claimed filesystem
/// object off its live pathname so we can verify `(dev, ino)` with zero TOCTOU race and restore it
/// untouched via pinned descriptors on mismatch or error.
#[cfg(unix)]
struct ClaimedEntry {
    stage_root: Arc<TrustedStageRoot>,
    orig_parent_fd: std::os::fd::OwnedFd,
    c_orig_name: std::ffi::CString,
    claim_dir_fd: std::os::fd::OwnedFd,
    c_claim_dir_name: std::ffi::CString,
    claimed_path: PathBuf,
}

#[cfg(unix)]
impl ClaimedEntry {
    fn cleanup_empty_claim_dir(self) {
        let ClaimedEntry {
            stage_root,
            claim_dir_fd,
            c_claim_dir_name,
            ..
        } = self;
        drop(claim_dir_fd);
        unsafe {
            libc::unlinkat(stage_root.fd(), c_claim_dir_name.as_ptr(), libc::AT_REMOVEDIR);
        }
    }

    /// Restores the claimed object back to its pinned `orig_parent_fd/c_orig_name` via FD-relative
    /// exclusive rename. If a concurrent writer already refilled the original name, leaves the
    /// original object safely preserved at `claimed_path` and returns `Err(claimed_path)`.
    fn restore(self) -> Result<(), PathBuf> {
        use std::os::fd::AsRawFd;
        match renameat_excl(
            self.claim_dir_fd.as_raw_fd(),
            &self.c_orig_name,
            self.orig_parent_fd.as_raw_fd(),
            &self.c_orig_name,
        ) {
            Ok(()) => {
                self.cleanup_empty_claim_dir();
                Ok(())
            }
            Err(_) => Err(self.claimed_path),
        }
    }
}

#[cfg(not(unix))]
struct ClaimedEntry {
    orig_path: PathBuf,
    claim_dir: PathBuf,
    claimed_path: PathBuf,
}

#[cfg(not(unix))]
impl ClaimedEntry {
    fn cleanup_empty_claim_dir(self) {
        let _ = std::fs::remove_dir(&self.claim_dir);
    }

    fn restore(self) -> Result<(), PathBuf> {
        match rename_excl(&self.claimed_path, &self.orig_path) {
            Ok(()) => {
                let _ = std::fs::remove_dir(&self.claim_dir);
                Ok(())
            }
            Err(_) => Err(self.claimed_path),
        }
    }
}

#[cfg(not(unix))]
fn claim_for_id_non_unix(path: &Path, _expected_id: FileId) -> Result<ClaimedEntry, IdOpError> {
    static CLAIM_SEQ: AtomicU64 = AtomicU64::new(1);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| IdOpError::Failed(format!("{} has no parent directory", path.display())))?;
    let name = path
        .file_name()
        .ok_or_else(|| IdOpError::Failed(format!("{} has no filename", path.display())))?;
    let seq = CLAIM_SEQ.fetch_add(1, Ordering::Relaxed);
    let claim_dir = parent.join(format!(".superapp-claim-{}-{seq}", std::process::id()));
    std::fs::create_dir(&claim_dir)
        .map_err(|e| IdOpError::Failed(format!("{}: {e}", path.display())))?;
    let claimed_path = claim_dir.join(name);
    if let Err(e) = rename_excl(path, &claimed_path) {
        let _ = std::fs::remove_dir(&claim_dir);
        return Err(IdOpError::Failed(format!("{}: {e}", path.display())));
    }
    Ok(ClaimedEntry {
        orig_path: path.to_path_buf(),
        claim_dir,
        claimed_path,
    })
}

#[cfg(unix)]
fn fstatat_id(parent_fd: libc::c_int, name: &std::ffi::CString) -> Option<(u64, u64)> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(parent_fd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0 {
        Some((st.st_dev as u64, st.st_ino as u64))
    } else {
        None
    }
}

/// 100% FD-relative recursive removal strictly inside our pinned `TrustedStageRoot` (restores
/// owner write bits on any read-only subdirectories copied from `0o555` source trees; never
/// follows symlinks and never resolves public pathnames).
#[cfg(unix)]
fn remove_subtree_at(parent_fd: libc::c_int, name: &std::ffi::CStr) {
    use std::ffi::{CStr, CString};
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(parent_fd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return;
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        unsafe {
            libc::unlinkat(parent_fd, name.as_ptr(), 0);
        }
        return;
    }
    let dfd = unsafe {
        libc::openat(
            parent_fd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dfd < 0 {
        unsafe {
            libc::unlinkat(parent_fd, name.as_ptr(), libc::AT_REMOVEDIR);
        }
        return;
    }
    unsafe {
        let _ = libc::fchmod(dfd, 0o700 as libc::mode_t);
    }
    let raw_dir = unsafe { libc::fdopendir(dfd) };
    if raw_dir.is_null() {
        unsafe {
            libc::close(dfd);
            libc::unlinkat(parent_fd, name.as_ptr(), libc::AT_REMOVEDIR);
        }
        return;
    }
    let dir = DirHandleGuard(raw_dir);
    let dir_fd = unsafe { libc::dirfd(dir.0) };
    let mut children: Vec<CString> = Vec::new();
    loop {
        set_errno_zero();
        let ent = unsafe { libc::readdir(dir.0) };
        if ent.is_null() {
            break;
        }
        let cname = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
        let bytes = cname.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        children.push(cname.to_owned());
    }
    for child in &children {
        remove_subtree_at(dir_fd, child);
    }
    drop(dir);
    unsafe {
        libc::unlinkat(parent_fd, name.as_ptr(), libc::AT_REMOVEDIR);
    }
}

#[cfg(not(unix))]
fn replace_file_pinned(
    path: &Path,
    expected_original: Option<&[u8]>,
    bytes: &[u8],
    create_only: bool,
) -> Result<(), String> {
    if create_only {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        return f.write_all(bytes).map_err(|e| format!("{}: {e}", path.display()));
    }
    if let Some(orig) = expected_original {
        let cur = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if cur != orig {
            return Err("the file changed on disk since it was read".into());
        }
    }
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn ensure_dest_free(to: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(to) {
        Ok(_) => Err(format!("{} is already there", to.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", to.display())),
    }
}

fn is_case_only_same_object(from: &Path, to: &Path) -> bool {
    if from == to || from.parent() != to.parent() {
        return false;
    }
    let (Some(a_name), Some(b_name)) = (
        from.file_name().and_then(|s| s.to_str()),
        to.file_name().and_then(|s| s.to_str()),
    ) else {
        return false;
    };
    if a_name == b_name || a_name.to_lowercase() != b_name.to_lowercase() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (
            std::fs::symlink_metadata(from),
            std::fs::symlink_metadata(to),
        ) {
            (Ok(a), Ok(b)) => {
                // Require identical object AND refuse regular-file hard links (`nlink > 1`).
                a.dev() == b.dev() && a.ino() == b.ino() && (a.is_dir() || a.nlink() == 1)
            }
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn check_cancelled(cancel: Option<&AtomicBool>) -> Result<(), std::io::Error> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "cancelled",
        ));
    }
    Ok(())
}

#[cfg(unix)]
struct DirHandleGuard(*mut libc::DIR);

#[cfg(unix)]
impl Drop for DirHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                libc::closedir(self.0);
            }
        }
    }
}

#[cfg(unix)]
struct CopyTreeCtx<'a> {
    /// Active copy's own staging root & newly created output root (never holds preserved user data).
    active_stage_ids: Vec<(u64, u64)>,
    /// Other cached `TrustedStageRoot` IDs on this `RealDisk`: skipped ONLY if proven empty at
    /// traversal time; non-empty recovery roots FAIL CLOSED so preserved data is never omitted!
    cached_stage_ids: Vec<(u64, u64)>,
    cancel: Option<&'a AtomicBool>,
}

#[cfg(unix)]
fn copy_tree_at(
    src_pfd: libc::c_int,
    src_name: &std::ffi::CStr,
    dst_pfd: libc::c_int,
    dst_name: &std::ffi::CStr,
    ctx: &mut CopyTreeCtx<'_>,
    depth: usize,
) -> std::io::Result<()> {
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    check_cancelled(ctx.cancel)?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(src_pfd, src_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let src_id = (st.st_dev as u64, st.st_ino as u64);
    if ctx.active_stage_ids.contains(&src_id) {
        return if depth == 0 {
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "cannot copy active staging directory",
            ))
        } else {
            Ok(())
        };
    }
    if ctx.cached_stage_ids.contains(&src_id) {
        let check_raw = unsafe {
            libc::openat(
                src_pfd,
                src_name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if check_raw < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let check_fd = unsafe { OwnedFd::from_raw_fd(check_raw) };
        if dir_is_empty_fd(check_fd.as_raw_fd()) {
            return if depth == 0 {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "cannot copy internal staging directory",
                ))
            } else {
                Ok(())
            };
        }
        return Err(std::io::Error::other(
            "cannot copy directory containing preserved recovery files",
        ));
    }
    let ftype = st.st_mode & libc::S_IFMT;
    if ftype == libc::S_IFLNK {
        let mut buf = vec![0u8; 4096];
        let target = loop {
            let n = unsafe {
                libc::readlinkat(
                    src_pfd,
                    src_name.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let n = n as usize;
            if n < buf.len() {
                buf.truncate(n);
                break CString::new(buf)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
            }
            if buf.len() >= 64 * 1024 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "symlink target too long",
                ));
            }
            buf.resize(buf.len() * 2, 0);
        };
        if unsafe { libc::symlinkat(target.as_ptr(), dst_pfd, dst_name.as_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        return Ok(());
    }
    if ftype == libc::S_IFREG {
        return copy_single_file_at(src_pfd, src_name, dst_pfd, dst_name, ctx.cancel);
    }
    if ftype != libc::S_IFDIR {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "entry is not a regular file, symlink, or directory",
        ));
    }

    // Pin source directory FD strictly with O_DIRECTORY | O_NOFOLLOW and verify identity.
    let sfd = unsafe {
        libc::openat(
            src_pfd,
            src_name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if sfd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut sfd_st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(sfd, &mut sfd_st) } != 0 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(sfd); }
        return Err(err);
    }
    if sfd_st.st_dev != st.st_dev || sfd_st.st_ino != st.st_ino {
        unsafe { libc::close(sfd); }
        return Err(std::io::Error::other("source directory changed during copy"));
    }
    // `fdopendir` takes ownership of `sfd` when non-null; `DirHandleGuard` closes both.
    let raw_dir = unsafe { libc::fdopendir(sfd) };
    if raw_dir.is_null() {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(sfd); }
        return Err(err);
    }
    let src_dir = DirHandleGuard(raw_dir);
    let src_dir_fd = unsafe { libc::dirfd(src_dir.0) };

    // Inside our private `0700` staging hierarchy, create the child dir with 0o700 so read-only
    // source directories can still be populated before `fchmod` restores exact permissions.
    if unsafe { libc::mkdirat(dst_pfd, dst_name.as_ptr(), 0o700 as libc::mode_t) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let dfd = unsafe {
        libc::openat(
            dst_pfd,
            dst_name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dfd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let dst_dir_guard = unsafe { OwnedFd::from_raw_fd(dfd) };
    if !dir_is_empty_fd(dst_dir_guard.as_raw_fd()) {
        return Err(std::io::Error::other(
            "newly created staging directory is unexpectedly non-empty",
        ));
    }
    if depth == 0 {
        let mut dst_dir_st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(dst_dir_guard.as_raw_fd(), &mut dst_dir_st) } == 0 {
            let out_id = (dst_dir_st.st_dev as u64, dst_dir_st.st_ino as u64);
            if !ctx.active_stage_ids.contains(&out_id) {
                ctx.active_stage_ids.push(out_id);
            }
        }
    }

    // Collect entry names from `src_dir` first, then recurse strictly via pinned FDs.
    let mut child_names: Vec<CString> = Vec::new();
    loop {
        check_cancelled(ctx.cancel)?;
        set_errno_zero();
        let ent = unsafe { libc::readdir(src_dir.0) };
        if ent.is_null() {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error().unwrap_or(0) != 0 {
                return Err(err);
            }
            break;
        }
        let cname = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
        let bytes = cname.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        child_names.push(cname.to_owned());
    }
    for cname in child_names {
        check_cancelled(ctx.cancel)?;
        copy_tree_at(
            src_dir_fd,
            &cname,
            dst_dir_guard.as_raw_fd(),
            &cname,
            ctx,
            depth + 1,
        )?;
    }
    let mode = (st.st_mode & 0o7777) as libc::mode_t;
    let _ = unsafe { libc::fchmod(dst_dir_guard.as_raw_fd(), mode) };
    Ok(())
}

#[cfg(unix)]
fn set_errno_zero() {
    #[cfg(target_os = "macos")]
    unsafe {
        *libc::__error() = 0;
    }
    #[cfg(target_os = "android")]
    unsafe {
        *libc::__errno() = 0;
    }
    #[cfg(target_os = "linux")]
    unsafe {
        *libc::__errno_location() = 0;
    }
}

#[cfg(unix)]
fn copy_single_file_at(
    src_pfd: libc::c_int,
    src_name: &std::ffi::CStr,
    dst_pfd: libc::c_int,
    dst_name: &std::ffi::CStr,
    cancel: Option<&AtomicBool>,
) -> std::io::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;

    check_cancelled(cancel)?;
    let sfd = unsafe {
        libc::openat(
            src_pfd,
            src_name.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if sfd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut src = unsafe { std::fs::File::from_raw_fd(sfd) };
    let src_meta = src.metadata()?;
    if !src_meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "source is not a regular file",
        ));
    }
    let orig_mode = (src_meta.mode() & 0o7777) as libc::c_uint;

    let dfd = unsafe {
        libc::openat(
            dst_pfd,
            dst_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if dfd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut dst = unsafe { std::fs::File::from_raw_fd(dfd) };

    let mut buf = [0u8; 64 * 1024];
    loop {
        check_cancelled(cancel)?;
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
    }
    unsafe {
        let _ = libc::fchmod(dst.as_raw_fd(), orig_mode as libc::mode_t);
    }
    #[cfg(target_os = "macos")]
    copy_macos_xattrs(&src, &dst);
    Ok(())
}

#[cfg(not(unix))]
fn copy_via_private_staging(
    from: &Path,
    to: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    fn copy_non_unix(from: &Path, to: &Path, cancel: Option<&AtomicBool>) -> std::io::Result<()> {
        check_cancelled(cancel)?;
        let meta = std::fs::symlink_metadata(from)?;
        let ft = meta.file_type();
        if ft.is_file() {
            let mut src = std::fs::File::open(from)?;
            let mut dst = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(to)?;
            let mut buf = [0u8; 64 * 1024];
            loop {
                check_cancelled(cancel)?;
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                dst.write_all(&buf[..n])?;
            }
            let _ = dst.set_permissions(meta.permissions());
            return Ok(());
        }
        if !ft.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{} is not a regular file or directory", from.display()),
            ));
        }
        std::fs::create_dir(to)?;
        for ent in std::fs::read_dir(from)? {
            check_cancelled(cancel)?;
            let ent = ent?;
            copy_non_unix(&ent.path(), &to.join(ent.file_name()), cancel)?;
        }
        let _ = std::fs::set_permissions(to, meta.permissions());
        Ok(())
    }
    copy_non_unix(from, to, cancel).map_err(|e| format!("{}: {e}", from.display()))
}

/// Preserves macOS extended attributes (including `com.apple.quarantine` on Mail attachments!)
/// across copied files via `flistxattr` / `fgetxattr` / `fsetxattr`.
#[cfg(target_os = "macos")]
fn copy_macos_xattrs(src: &std::fs::File, dst: &std::fs::File) {
    use std::os::fd::AsRawFd;
    let sfd = src.as_raw_fd();
    let dfd = dst.as_raw_fd();
    let list_len = unsafe { libc::flistxattr(sfd, std::ptr::null_mut(), 0, 0) };
    if list_len <= 0 || list_len > 256 * 1024 {
        return;
    }
    let mut names = vec![0u8; list_len as usize];
    let got = unsafe {
        libc::flistxattr(sfd, names.as_mut_ptr().cast(), names.len(), 0)
    };
    if got <= 0 {
        return;
    }
    for name in names[..got as usize].split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let Ok(c_name) = std::ffi::CString::new(name) else {
            continue;
        };
        let vlen = unsafe { libc::fgetxattr(sfd, c_name.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
        if !(0..=256 * 1024).contains(&vlen) {
            continue;
        }
        let mut val = vec![0u8; vlen as usize];
        let vgot = unsafe {
            libc::fgetxattr(
                sfd,
                c_name.as_ptr(),
                val.as_mut_ptr().cast(),
                val.len(),
                0,
                0,
            )
        };
        if vgot >= 0 {
            unsafe {
                let _ = libc::fsetxattr(
                    dfd,
                    c_name.as_ptr(),
                    val.as_ptr().cast(),
                    vgot as usize,
                    0,
                    0,
                );
            }
        }
    }
}

fn sweep_partial(path: &Path) -> std::io::Result<()> {
    let ft = std::fs::symlink_metadata(path)?.file_type();
    if ft.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

#[cfg(target_os = "macos")]
fn rename_excl(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    const RENAME_EXCL: libc::c_uint = 0x0000_0004;
    unsafe extern "C" {
        fn renamex_np(
            from: *const libc::c_char,
            to: *const libc::c_char,
            flags: libc::c_uint,
        ) -> libc::c_int;
    }
    let f = CString::new(from.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let t = CString::new(to.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    if unsafe { renamex_np(f.as_ptr(), t.as_ptr(), RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn rename_excl(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    const RENAME_NOREPLACE: libc::c_uint = 1;
    let f = CString::new(from.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let t = CString::new(to.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            f.as_ptr(),
            libc::AT_FDCWD,
            t.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    // Modern Linux (ext4/f2fs/btrfs/tmpfs) AND Android MediaProvider FUSE (`FuseDaemon.cpp`:
    // `if (flags & ~RENAME_NOREPLACE) return EINVAL`) natively support `RENAME_NOREPLACE` in O(1)!
    // If a legacy filesystem (e.g. exFAT/vfat USB stick) returns ENOSYS/EINVAL/EOPNOTSUPP:
    //  - If source & destination parent are on DIFFERENT devices, return `EXDEV` (cross-volume move).
    //  - Otherwise FAIL CLOSED — NEVER fall back to non-atomic check+rename, placeholder clobber,
    //    or unchecked `link()+unlink()`!
    if matches!(
        err.raw_os_error(),
        Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
    ) {
        use std::os::unix::fs::MetadataExt;
        if let Ok(src_meta) = std::fs::symlink_metadata(from) {
            let dst_parent = to
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("/"));
            if let Ok(dst_parent_meta) = std::fs::metadata(dst_parent)
                && src_meta.dev() != dst_parent_meta.dev()
            {
                return Err(std::io::Error::from_raw_os_error(libc::EXDEV));
            }
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "atomic no-overwrite rename is not supported on this filesystem",
        ));
    }
    Err(err)
}

#[cfg(not(any(target_os = "macos", target_os = "android", target_os = "linux")))]
fn rename_excl(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
fn macos_trash_item(path: &Path) -> Result<PathBuf, String> {
    use objc::rc::autoreleasepool;
    use objc::runtime::{BOOL, NO, Object, YES};
    use objc::{class, msg_send, sel, sel_impl};
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("invalid NUL byte in path {}", path.display()))?;

    autoreleasepool(|| unsafe {
        let ns_str: *mut Object = msg_send![class!(NSString), stringWithUTF8String: c_path.as_ptr()];
        if ns_str.is_null() {
            return Err(format!("could not represent path {}", path.display()));
        }
        let url: *mut Object = msg_send![class!(NSURL), fileURLWithPath: ns_str];
        let fm: *mut Object = msg_send![class!(NSFileManager), defaultManager];
        let mut resulting: *mut Object = std::ptr::null_mut();
        let mut error: *mut Object = std::ptr::null_mut();
        let ok: BOOL = msg_send![
            fm,
            trashItemAtURL: url
            resultingItemURL: &mut resulting
            error: &mut error
        ];
        if ok == YES && !resulting.is_null() {
            let res_path: *mut Object = msg_send![resulting, path];
            let utf8: *const libc::c_char = msg_send![res_path, UTF8String];
            if !utf8.is_null() {
                let s = CStr::from_ptr(utf8).to_string_lossy().into_owned();
                return Ok(PathBuf::from(s));
            }
            return Err("Finder Trash succeeded but returned no resulting path".into());
        }
        if ok == NO && !error.is_null() {
            let desc: *mut Object = msg_send![error, localizedDescription];
            let utf8: *const libc::c_char = msg_send![desc, UTF8String];
            if !utf8.is_null() {
                let msg = CStr::from_ptr(utf8).to_string_lossy().into_owned();
                return Err(format!("{}: {msg}", path.display()));
            }
        }
        Err(format!("could not move {} to Trash", path.display()))
    })
}

// ---------------------------------------------------------------------------
// MemDisk (deterministic in-memory filesystem for tests & demo mode)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum MemNodeKind {
    Dir,
    File(Vec<u8>),
    Symlink(String),
}

#[derive(Clone, Debug)]
struct MemNode {
    ino: u64,
    modified_secs: i64,
    kind: MemNodeKind,
}

struct MemState {
    next_ino: u64,
    trash_seq: u64,
    nodes: BTreeMap<PathBuf, MemNode>,
}

/// Deterministic in-memory filesystem supporting symlinks, `(dev, ino)` tracking,
/// configurable OS Trash availability, and full write safety invariants.
pub struct MemDisk {
    home: PathBuf,
    trash_root: PathBuf,
    trash_supported: bool,
    state: Mutex<MemState>,
}

impl MemDisk {
    pub fn new(trash_supported: bool) -> Self {
        let home = PathBuf::from("/Users/demo");
        let trash_root = PathBuf::from("/Users/demo/.Trash");
        let mut nodes = BTreeMap::new();
        let ts = 1_796_342_400; // 2026-12-04 UTC
        nodes.insert(
            PathBuf::from("/"),
            MemNode {
                ino: 1,
                modified_secs: ts,
                kind: MemNodeKind::Dir,
            },
        );
        nodes.insert(
            PathBuf::from("/Users"),
            MemNode {
                ino: 2,
                modified_secs: ts,
                kind: MemNodeKind::Dir,
            },
        );
        nodes.insert(
            home.clone(),
            MemNode {
                ino: 3,
                modified_secs: ts,
                kind: MemNodeKind::Dir,
            },
        );
        nodes.insert(
            trash_root.clone(),
            MemNode {
                ino: 4,
                modified_secs: ts,
                kind: MemNodeKind::Dir,
            },
        );
        Self {
            home,
            trash_root,
            trash_supported,
            state: Mutex::new(MemState {
                next_ino: 10,
                trash_seq: 1,
                nodes,
            }),
        }
    }

    pub fn seed_dir(&self, real_path: impl AsRef<Path>, modified_secs: i64) {
        let mut g = self.state.lock().expect("memdisk lock");
        let p = clean_path(real_path.as_ref());
        // Ensure ancestors exist.
        let mut acc = PathBuf::from("/");
        for comp in p.components().skip(1) {
            acc.push(comp);
            if !g.nodes.contains_key(&acc) {
                let ino = g.next_ino;
                g.next_ino += 1;
                g.nodes.insert(
                    acc.clone(),
                    MemNode {
                        ino,
                        modified_secs,
                        kind: MemNodeKind::Dir,
                    },
                );
            }
        }
    }

    pub fn seed_file(&self, real_path: impl AsRef<Path>, bytes: Vec<u8>, modified_secs: i64) {
        let p = clean_path(real_path.as_ref());
        if let Some(parent) = p.parent() {
            self.seed_dir(parent, modified_secs);
        }
        let mut g = self.state.lock().expect("memdisk lock");
        let ino = g.next_ino;
        g.next_ino += 1;
        g.nodes.insert(
            p,
            MemNode {
                ino,
                modified_secs,
                kind: MemNodeKind::File(bytes),
            },
        );
    }

    pub fn seed_symlink(&self, real_path: impl AsRef<Path>, target: impl Into<String>, modified_secs: i64) {
        let p = clean_path(real_path.as_ref());
        if let Some(parent) = p.parent() {
            self.seed_dir(parent, modified_secs);
        }
        let mut g = self.state.lock().expect("memdisk lock");
        let ino = g.next_ino;
        g.next_ino += 1;
        g.nodes.insert(
            p,
            MemNode {
                ino,
                modified_secs,
                kind: MemNodeKind::Symlink(target.into()),
            },
        );
    }

    fn resolve_target<'a>(state: &'a MemState, path: &Path) -> Option<(&'a MemNode, bool)> {
        let mut cur = clean_path(path);
        for _ in 0..16 {
            let node = state.nodes.get(&cur)?;
            match &node.kind {
                MemNodeKind::Symlink(target) => {
                    let next = if target.starts_with('/') {
                        PathBuf::from(target)
                    } else {
                        cur.parent().unwrap_or(Path::new("/")).join(target)
                    };
                    cur = clean_path(&next);
                }
                _ => return Some((node, false)),
            }
        }
        None
    }

    fn entry_for(&self, state: &MemState, path: &Path, node: &MemNode) -> FileEntry {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".into());
        let (is_symlink, symlink_target, broken_symlink, is_dir, size_bytes, modified_secs) =
            match &node.kind {
                MemNodeKind::Dir => (false, None, false, true, 0, node.modified_secs),
                MemNodeKind::File(b) => (false, None, false, false, b.len() as u64, node.modified_secs),
                MemNodeKind::Symlink(t) => match Self::resolve_target(state, path) {
                    Some((target_node, _)) => match &target_node.kind {
                        MemNodeKind::Dir => {
                            (true, Some(t.clone()), false, true, 0, target_node.modified_secs)
                        }
                        MemNodeKind::File(b) => (
                            true,
                            Some(t.clone()),
                            false,
                            false,
                            b.len() as u64,
                            target_node.modified_secs,
                        ),
                        MemNodeKind::Symlink(_) => {
                            (true, Some(t.clone()), true, false, 0, node.modified_secs)
                        }
                    },
                    None => (true, Some(t.clone()), true, false, 0, node.modified_secs),
                },
            };
        let (modified_label, modified_ymd) = format_unix_date_utc(modified_secs);
        FileEntry {
            kind: FileKind::from_name(&name, is_dir),
            hidden: name.starts_with('.'),
            name,
            path: display_path_with_home(&self.home, path),
            is_dir,
            is_symlink,
            symlink_target,
            broken_symlink,
            size_bytes,
            modified_secs,
            modified_label,
            modified_ymd,
            read_only: false,
        }
    }

    fn move_locked(g: &mut MemState, from: &Path, to: &Path) -> Result<(), String> {
        if from == to {
            return Err(format!("{} is already there", to.display()));
        }
        let src = g
            .nodes
            .get(from)
            .cloned()
            .ok_or_else(|| format!("{}: not found", from.display()))?;
        if matches!(src.kind, MemNodeKind::Dir) && to.starts_with(from) {
            return Err(format!("{} cannot be moved inside itself", from.display()));
        }
        if g.nodes.contains_key(to) {
            return Err(format!("{} is already there", to.display()));
        }
        let parent = to
            .parent()
            .ok_or_else(|| format!("{} has no parent", to.display()))?;
        if !matches!(g.nodes.get(parent).map(|n| &n.kind), Some(MemNodeKind::Dir)) {
            return Err(format!("{}: destination parent does not exist", to.display()));
        }
        let keys: Vec<PathBuf> = g
            .nodes
            .keys()
            .filter(|k| *k == from || (matches!(src.kind, MemNodeKind::Dir) && k.starts_with(from)))
            .cloned()
            .collect();
        for old_p in keys {
            if let Some(node) = g.nodes.remove(&old_p) {
                let rel = old_p.strip_prefix(from).unwrap_or(Path::new(""));
                let new_p = if rel.as_os_str().is_empty() {
                    to.to_path_buf()
                } else {
                    to.join(rel)
                };
                g.nodes.insert(new_p, node);
            }
        }
        Ok(())
    }

    fn trash_locked(&self, g: &mut MemState, p: &Path) -> Result<PathBuf, String> {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "item".into());
        let seq = g.trash_seq;
        g.trash_seq += 1;
        let cand = self.trash_root.join(&name);
        let dst = if g.nodes.contains_key(&cand) {
            self.trash_root.join(format!("{name}.{seq}"))
        } else {
            cand
        };
        Self::move_locked(g, p, &dst)?;
        Ok(dst)
    }

    fn remove_empty_dir_locked(g: &mut MemState, p: &Path) -> Result<(), String> {
        match g.nodes.get(p) {
            Some(MemNode { kind: MemNodeKind::Dir, .. }) => {}
            _ => return Err(format!("{}: not a directory", p.display())),
        }
        let has_children = g.nodes.keys().any(|k| k != p && k.starts_with(p));
        if has_children {
            return Err(format!("{}: directory is not empty", p.display()));
        }
        g.nodes.remove(p);
        Ok(())
    }
}

fn clean_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for comp in p.components() {
        match comp {
            std::path::Component::RootDir | std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(seg) => out.push(seg),
            std::path::Component::Prefix(_) => {}
        }
    }
    out
}

impl Disk for MemDisk {
    fn home_dir(&self) -> PathBuf {
        self.home.clone()
    }

    fn trash_supported(&self) -> bool {
        self.trash_supported
    }

    fn is_virtual_mem_disk(&self) -> bool {
        true
    }

    fn list_dir(&self, dir: &Path) -> Result<Vec<FileEntry>, String> {
        let dir = clean_path(dir);
        let g = self.state.lock().expect("memdisk lock");
        let resolved_dir = match g.nodes.get(&dir) {
            Some(n) => match &n.kind {
                MemNodeKind::Dir => dir.clone(),
                MemNodeKind::Symlink(t) => {
                    let next = if t.starts_with('/') {
                        PathBuf::from(t)
                    } else {
                        dir.parent().unwrap_or(Path::new("/")).join(t)
                    };
                    let next = clean_path(&next);
                    match g.nodes.get(&next) {
                        Some(MemNode { kind: MemNodeKind::Dir, .. }) => next,
                        _ => return Err(format!("{}: not a directory", dir.display())),
                    }
                }
                MemNodeKind::File(_) => return Err(format!("{}: not a directory", dir.display())),
            },
            None => return Err(format!("{}: no such directory", dir.display())),
        };
        let mut out = Vec::new();
        for (p, node) in &g.nodes {
            if p.parent() == Some(resolved_dir.as_path()) && p != &resolved_dir {
                let child_display_real = dir.join(p.file_name().unwrap_or_default());
                out.push(self.entry_for(&g, &child_display_real, node));
            }
        }
        sort_file_entries(&mut out, FileSort::NameAsc);
        Ok(out)
    }

    fn stat(&self, path: &Path) -> Result<Option<FileEntry>, String> {
        let p = clean_path(path);
        let g = self.state.lock().expect("memdisk lock");
        Ok(g.nodes.get(&p).map(|n| self.entry_for(&g, &p, n)))
    }

    fn file_id(&self, path: &Path) -> Result<Option<FileId>, String> {
        let p = clean_path(path);
        let g = self.state.lock().expect("memdisk lock");
        Ok(g.nodes.get(&p).map(|n| FileId { dev: 1, ino: n.ino }))
    }

    fn file_fingerprint(&self, path: &Path) -> Result<Option<FileFingerprint>, String> {
        let p = clean_path(path);
        let g = self.state.lock().expect("memdisk lock");
        let Some((node, _)) = Self::resolve_target(&g, &p) else {
            return Ok(None);
        };
        let size_bytes = match &node.kind {
            MemNodeKind::File(b) => b.len() as u64,
            _ => 0,
        };
        Ok(Some(FileFingerprint {
            dev: 1,
            ino: node.ino,
            size_bytes,
            modified_secs: node.modified_secs,
            modified_nanos: 0,
        }))
    }

    fn read_file(&self, path: &Path, max: usize) -> Result<Vec<u8>, String> {
        let p = clean_path(path);
        let g = self.state.lock().expect("memdisk lock");
        let Some((node, _)) = Self::resolve_target(&g, &p) else {
            return Err(format!("{}: not found", p.display()));
        };
        match &node.kind {
            MemNodeKind::File(b) => Ok(b[..b.len().min(max)].to_vec()),
            MemNodeKind::Dir => Err(format!("{} is a directory", p.display())),
            MemNodeKind::Symlink(_) => Err(format!("{} is a broken symlink", p.display())),
        }
    }

    fn make_dir(&self, path: &Path) -> Result<(), String> {
        let p = clean_path(path);
        if self.home.starts_with(&p) {
            return Err("cannot overwrite a root or home directory".into());
        }
        let mut g = self.state.lock().expect("memdisk lock");
        if g.nodes.contains_key(&p) {
            return Err(format!("{} is already there", p.display()));
        }
        let parent = p
            .parent()
            .ok_or_else(|| format!("{} has no parent", p.display()))?;
        if !matches!(g.nodes.get(parent).map(|n| &n.kind), Some(MemNodeKind::Dir)) {
            return Err(format!("{}: parent directory does not exist", p.display()));
        }
        let ino = g.next_ino;
        g.next_ino += 1;
        g.nodes.insert(
            p,
            MemNode {
                ino,
                modified_secs: 1_796_342_400,
                kind: MemNodeKind::Dir,
            },
        );
        Ok(())
    }

    fn copy_path(&self, from: &Path, to: &Path) -> Result<(), String> {
        let from = clean_path(from);
        let to = clean_path(to);
        let mut g = self.state.lock().expect("memdisk lock");
        let src = g
            .nodes
            .get(&from)
            .cloned()
            .ok_or_else(|| format!("{}: not found", from.display()))?;
        if matches!(src.kind, MemNodeKind::Dir) && (to == from || to.starts_with(&from)) {
            return Err(format!("{} cannot be copied inside itself", from.display()));
        }
        if g.nodes.contains_key(&to) {
            return Err(format!("{} is already there", to.display()));
        }
        let parent = to
            .parent()
            .ok_or_else(|| format!("{} has no parent", to.display()))?;
        if !matches!(g.nodes.get(parent).map(|n| &n.kind), Some(MemNodeKind::Dir)) {
            return Err(format!("{}: destination parent does not exist", to.display()));
        }
        let subtree: Vec<(PathBuf, MemNode)> = if matches!(src.kind, MemNodeKind::Dir) {
            g.nodes
                .iter()
                .filter(|(k, _)| *k == &from || k.starts_with(&from))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        } else {
            vec![(from.clone(), src)]
        };
        for (old_p, mut node) in subtree {
            let rel = old_p.strip_prefix(&from).unwrap_or(Path::new(""));
            let new_p = if rel.as_os_str().is_empty() {
                to.clone()
            } else {
                to.join(rel)
            };
            let ino = g.next_ino;
            g.next_ino += 1;
            node.ino = ino;
            g.nodes.insert(new_p, node);
        }
        Ok(())
    }

    fn move_path(&self, from: &Path, to: &Path) -> Result<(), String> {
        let from = clean_path(from);
        let to = clean_path(to);
        if self.home.starts_with(&from) || self.home.starts_with(&to) {
            return Err("cannot move or rename a root or home directory".into());
        }
        if from == to {
            return Err(format!("{} is already there", to.display()));
        }
        let mut g = self.state.lock().expect("memdisk lock");
        Self::move_locked(&mut g, &from, &to)
    }

    fn trash(&self, path: &Path) -> Result<PathBuf, String> {
        if !self.trash_supported {
            return Err("OS Trash is not available on this platform".into());
        }
        let p = clean_path(path);
        if self.home.starts_with(&p) {
            return Err("cannot trash a root directory".into());
        }
        let mut g = self.state.lock().expect("memdisk lock");
        self.trash_locked(&mut g, &p)
    }

    fn permanent_delete(&self, path: &Path) -> Result<(), String> {
        let p = clean_path(path);
        if self.home.starts_with(&p) {
            return Err("cannot delete a root directory".into());
        }
        let mut g = self.state.lock().expect("memdisk lock");
        let src = g
            .nodes
            .get(&p)
            .cloned()
            .ok_or_else(|| format!("{}: not found", p.display()))?;
        if matches!(src.kind, MemNodeKind::Dir) {
            let keys: Vec<PathBuf> = g
                .nodes
                .keys()
                .filter(|k| *k == &p || k.starts_with(&p))
                .cloned()
                .collect();
            for k in keys {
                g.nodes.remove(&k);
            }
        } else {
            g.nodes.remove(&p);
        }
        Ok(())
    }

    fn remove_empty_dir(&self, path: &Path) -> Result<(), String> {
        let p = clean_path(path);
        if self.home.starts_with(&p) {
            return Err("cannot remove a root or home directory".into());
        }
        let mut g = self.state.lock().expect("memdisk lock");
        Self::remove_empty_dir_locked(&mut g, &p)
    }

    fn move_if_id(&self, from: &Path, to: &Path, expected_id: FileId) -> Result<(), IdOpError> {
        let from = clean_path(from);
        let to = clean_path(to);
        if self.home.starts_with(&from) || self.home.starts_with(&to) {
            return Err(IdOpError::Failed(
                "cannot move or rename a root or home directory".into(),
            ));
        }
        let mut g = self.state.lock().expect("memdisk lock");
        match g.nodes.get(&from) {
            Some(n) if FileId { dev: 1, ino: n.ino } == expected_id => {
                Self::move_locked(&mut g, &from, &to).map_err(IdOpError::Failed)
            }
            Some(_) => Err(IdOpError::Failed("was replaced by a different object".into())),
            None => Err(IdOpError::Failed("is no longer there".into())),
        }
    }

    fn trash_if_id(&self, path: &Path, expected_id: FileId) -> Result<PathBuf, IdOpError> {
        if !self.trash_supported {
            return Err(IdOpError::Failed(
                "OS Trash is not available on this platform".into(),
            ));
        }
        let p = clean_path(path);
        if self.home.starts_with(&p) {
            return Err(IdOpError::Failed("cannot trash a root directory".into()));
        }
        let mut g = self.state.lock().expect("memdisk lock");
        match g.nodes.get(&p) {
            Some(n) if FileId { dev: 1, ino: n.ino } == expected_id => {
                self.trash_locked(&mut g, &p).map_err(IdOpError::Failed)
            }
            Some(_) => Err(IdOpError::Failed("was replaced by a different object".into())),
            None => Err(IdOpError::Failed("is no longer there".into())),
        }
    }

    fn remove_empty_dir_if_id(&self, path: &Path, expected_id: FileId) -> Result<(), IdOpError> {
        let p = clean_path(path);
        if self.home.starts_with(&p) {
            return Err(IdOpError::Failed(
                "cannot remove a root or home directory".into(),
            ));
        }
        let mut g = self.state.lock().expect("memdisk lock");
        match g.nodes.get(&p) {
            Some(n) if FileId { dev: 1, ino: n.ino } == expected_id => {
                Self::remove_empty_dir_locked(&mut g, &p).map_err(IdOpError::Failed)
            }
            Some(_) => Err(IdOpError::Failed("was replaced by a different object".into())),
            None => Err(IdOpError::Failed("is no longer there".into())),
        }
    }

    fn replace_file(
        &self,
        path: &Path,
        expected_original: Option<&[u8]>,
        bytes: &[u8],
        create_only: bool,
    ) -> Result<(), String> {
        let p = clean_path(path);
        if self.home.starts_with(&p) {
            return Err("cannot overwrite a root or home directory".into());
        }
        let mut g = self.state.lock().expect("memdisk lock");
        if let Some(existing) = g.nodes.get(&p) {
            if create_only {
                return Err(format!("{} already exists", p.display()));
            }
            match &existing.kind {
                MemNodeKind::Dir => return Err(format!("{} is a directory", p.display())),
                MemNodeKind::File(old) => {
                    if let Some(orig) = expected_original
                        && old.as_slice() != orig
                    {
                        return Err("the file changed on disk since it was read".into());
                    }
                    let ino = existing.ino;
                    g.nodes.insert(
                        p,
                        MemNode {
                            ino,
                            modified_secs: 1_796_342_500,
                            kind: MemNodeKind::File(bytes.to_vec()),
                        },
                    );
                    return Ok(());
                }
                MemNodeKind::Symlink(_) => {
                    return Err(format!("{} is a symlink", p.display()));
                }
            }
        }
        let parent = p
            .parent()
            .ok_or_else(|| format!("{} has no parent", p.display()))?;
        if !matches!(g.nodes.get(parent).map(|n| &n.kind), Some(MemNodeKind::Dir)) {
            return Err(format!("{}: parent directory does not exist", p.display()));
        }
        let ino = g.next_ino;
        g.next_ino += 1;
        g.nodes.insert(
            p,
            MemNode {
                ino,
                modified_secs: 1_796_342_500,
                kind: MemNodeKind::File(bytes.to_vec()),
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_disk_no_overwrite_case_rename_symlink_and_atomic_replace() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let disk = RealDisk::with_home(root.to_path_buf());

        let a_dir = root.join("alpha");
        disk.make_dir(&a_dir).unwrap();
        assert!(disk.make_dir(&a_dir).unwrap_err().contains("already there"));

        let f1 = a_dir.join("notes.md");
        disk.replace_file(&f1, None, b"hello", true).unwrap();
        assert!(disk.replace_file(&f1, None, b"dup", true).unwrap_err().contains("already exists"));
        assert!(
            disk.replace_file(&f1, Some(b"wrong"), b"new", false)
                .unwrap_err()
                .contains("changed on disk")
        );
        disk.replace_file(&f1, Some(b"hello"), b"updated", false).unwrap();
        assert_eq!(disk.read_file(&f1, 1024).unwrap(), b"updated");

        // Copy directory tree + refuse copy into itself + refuse overwrite
        let b_dir = root.join("beta");
        disk.copy_path(&a_dir, &b_dir).unwrap();
        assert_eq!(disk.read_file(&b_dir.join("notes.md"), 1024).unwrap(), b"updated");
        assert!(disk.copy_path(&a_dir, &b_dir).unwrap_err().contains("already there"));
        assert!(
            disk.copy_path(&a_dir, &a_dir.join("nested"))
                .unwrap_err()
                .contains("inside itself")
        );

        // Case-only rename works cleanly on APFS and case-sensitive volumes alike
        let upper = a_dir.join("Notes.md");
        disk.move_path(&f1, &upper).unwrap();
        assert_eq!(disk.read_file(&upper, 1024).unwrap(), b"updated");
        disk.move_path(&upper, &f1).unwrap();

        // Symlink copied as symlink
        #[cfg(unix)]
        {
            let link = root.join("link.md");
            std::os::unix::fs::symlink(&f1, &link).unwrap();
            let link_copy = root.join("link-copy.md");
            disk.copy_path(&link, &link_copy).unwrap();
            assert!(std::fs::symlink_metadata(&link_copy).unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read_link(&link_copy).unwrap(), f1);
        }

        // Read-only disk refuses all mutations
        let ro = RealDisk::read_only();
        assert!(ro.make_dir(&root.join("ro_dir")).unwrap_err().contains("--demo-disk"));
        assert!(ro.permanent_delete(&f1).unwrap_err().contains("--demo-disk"));
    }

    #[test]
    fn real_disk_hardening_dir_case_rename_symlink_write_refusal_hardlink_fifo_and_roots() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let disk = RealDisk::with_home(root.to_path_buf());

        // 1. Case-only directory rename (`Reports` -> `reports`) succeeds (never rejected as inside itself!).
        let reports_upper = root.join("Reports");
        let reports_lower = root.join("reports");
        disk.make_dir(&reports_upper).unwrap();
        disk.move_path(&reports_upper, &reports_lower).unwrap();
        assert!(disk.stat(&reports_lower).unwrap().is_some());

        // 2. Hard links sharing inode MUST be refused (not POSIX no-op!).
        let hl_a = root.join("link_a.txt");
        let hl_b = root.join("link_b.txt");
        disk.replace_file(&hl_a, None, b"shared", true).unwrap();
        std::fs::hard_link(&hl_a, &hl_b).unwrap();
        assert!(
            disk.move_path(&hl_a, &hl_b).is_err(),
            "hard-link move onto distinct name must fail"
        );
        // Even case-variant hard link with nlink > 1 must be refused on case-sensitive FS,
        // and different-name hard links are always refused.

        // 3. `replace_file` (`files.write`) strictly refuses writing through a symlink!
        #[cfg(unix)]
        {
            let secret = root.join("secret.txt");
            disk.replace_file(&secret, None, b"keep-me", true).unwrap();
            let sym = root.join("innocent.txt");
            std::os::unix::fs::symlink(&secret, &sym).unwrap();
            let err = disk.replace_file(&sym, None, b"pwned", false).unwrap_err();
            assert!(
                err.contains("symbolic link"),
                "replace_file must refuse symlink target, got: {err}"
            );
            assert_eq!(disk.read_file(&secret, 64).unwrap(), b"keep-me");
        }

        // 4. FIFO read & copy fail immediately without blocking!
        #[cfg(unix)]
        {
            let fifo = root.join("named.pipe");
            let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
            let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed");
            assert!(disk.read_file(&fifo, 64).is_err(), "reading FIFO must fail without blocking");
            assert!(
                disk.copy_path(&fifo, &root.join("copied.pipe")).is_err(),
                "copying FIFO must fail without blocking"
            );
        }

        // 5. Root & home canonical `(dev, ino)` guards protect `/` and `home` even via symlink!
        assert!(disk.permanent_delete(Path::new("/")).is_err());
        assert!(disk.permanent_delete(root).is_err());
        assert!(disk.trash(Path::new("/")).is_err());
        assert!(disk.trash(root).is_err());
        #[cfg(unix)]
        {
            let home_link = root.join("home_alias");
            std::os::unix::fs::symlink(root, &home_link).unwrap();
            assert!(
                disk.permanent_delete(&home_link).is_err(),
                "symlink to home root must be protected"
            );
        }

        // 6. macOS copy preserves `com.apple.quarantine` xattr!
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt;
            let qsrc = root.join("att.txt");
            let qdst = root.join("att_copy.txt");
            disk.replace_file(&qsrc, None, b"mail payload", true).unwrap();
            let c_src = std::ffi::CString::new(qsrc.as_os_str().as_bytes()).unwrap();
            let qval = b"0081;00000000;Superapp;";
            let set_rc = unsafe {
                libc::setxattr(
                    c_src.as_ptr(),
                    c"com.apple.quarantine".as_ptr(),
                    qval.as_ptr().cast(),
                    qval.len(),
                    0,
                    libc::XATTR_NOFOLLOW,
                )
            };
            assert_eq!(set_rc, 0);
            disk.copy_path(&qsrc, &qdst).unwrap();
            let c_dst = std::ffi::CString::new(qdst.as_os_str().as_bytes()).unwrap();
            let got = unsafe {
                libc::getxattr(
                    c_dst.as_ptr(),
                    c"com.apple.quarantine".as_ptr(),
                    std::ptr::null_mut(),
                    0,
                    0,
                    libc::XATTR_NOFOLLOW,
                )
            };
            assert!(got > 0, "copied file must retain com.apple.quarantine xattr");
        }
        // 7. Root, home, and ANCESTOR of home guards protect move/rename/replace/delete too!
        let parent_of_home = root.parent().unwrap().to_path_buf();
        assert!(
            disk.move_path(root, &parent_of_home.join("moved_home")).is_err(),
            "moving home directory must be refused"
        );
        assert!(
            disk.permanent_delete(&parent_of_home).is_err(),
            "deleting ancestor of home must be refused"
        );

        // 8. Atomic `claim_for_id` (`move_if_id` / `remove_empty_dir_if_id`): if a file is
        // replaced externally, Undo fails AND leaves the foreign replacement completely untouched!
        let orig = root.join("undo_target.txt");
        let dst = root.join("undo_restored.txt");
        disk.replace_file(&orig, None, b"v1", true).unwrap();
        let old_id = disk.file_id(&orig).unwrap().unwrap();
        // External editor replaces `orig` with a brand-new inode.
        std::fs::remove_file(&orig).unwrap();
        disk.replace_file(&orig, None, b"external-new-data", true).unwrap();
        let new_id = disk.file_id(&orig).unwrap().unwrap();
        assert_ne!(old_id, new_id);
        let err = disk.move_if_id(&orig, &dst, old_id).unwrap_err();
        assert!(err.to_string().contains("replaced"), "expected replaced error, got: {err}");
        assert_eq!(std::fs::read(&orig).unwrap(), b"external-new-data");
        assert!(!dst.exists(), "foreign replacement must NOT be moved");

        // 8b. Private-staging directory copy refuses clobbering an existing directory B and leaves
        // zero `.superapp-copy-*` staging dirs behind!
        let copy_src = root.join("staged_src");
        let existing_b = root.join("existing_b");
        std::fs::create_dir_all(&copy_src).unwrap();
        std::fs::write(copy_src.join("x.txt"), b"from src").unwrap();
        std::fs::create_dir_all(&existing_b).unwrap();
        std::fs::write(existing_b.join("precious.txt"), b"must survive").unwrap();
        assert!(disk.copy_path(&copy_src, &existing_b).is_err());
        assert_eq!(
            std::fs::read(existing_b.join("precious.txt")).unwrap(),
            b"must survive"
        );
        assert!(
            std::fs::read_dir(root)
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().starts_with(".superapp-copy-")),
            "failed copy must leave zero leftover staging dirs"
        );

        // 8c. `ClaimedEntry::restore()` returns `Err(preserved_path)` when a concurrent writer
        // refills `orig_path` instead of silently stranding/deleting the original!
        let c_orig = root.join("claim_orig.txt");
        disk.replace_file(&c_orig, None, b"original-valuable", true).unwrap();
        let c_id = disk.file_id(&c_orig).unwrap().unwrap();
        let claimed = disk.claim_for_id(&c_orig, c_id).unwrap();
        // Concurrent writer refills `c_orig` while claimed!
        disk.replace_file(&c_orig, None, b"concurrent-writer", true).unwrap();
        let preserved = claimed.restore().unwrap_err();
        assert_eq!(std::fs::read(&preserved).unwrap(), b"original-valuable");
        assert_eq!(std::fs::read(&c_orig).unwrap(), b"concurrent-writer");
        // Clean up preserved file & claim dir.
        let p_dir = preserved.parent().unwrap().to_path_buf();
        let _ = std::fs::remove_file(&preserved);
        let _ = std::fs::remove_dir(&p_dir);

        // 8d. Trusted staging root isolation: `open_verified_trusted_base` rejects world-writable
        // non-sticky dirs and symlinks; staging root lives outside `root` (zero `.superapp-*` in
        // `root`) and cleanly sweeps a `0o555` staged copy on collision via FD-relative removal!
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bad_dir = root.join("world_writable_no_sticky");
            std::fs::create_dir(&bad_dir).unwrap();
            std::fs::set_permissions(&bad_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
            assert!(
                open_verified_trusted_base(&bad_dir).is_none(),
                "world-writable non-sticky directory must be rejected as staging base"
            );
            let _ = std::fs::set_permissions(&bad_dir, std::fs::Permissions::from_mode(0o700));

            let ro_src = root.join("ro_staged_src");
            let ro_nested = ro_src.join("nested");
            std::fs::create_dir_all(&ro_nested).unwrap();
            std::fs::write(ro_nested.join("f.txt"), b"readonly").unwrap();
            std::fs::set_permissions(&ro_nested, std::fs::Permissions::from_mode(0o555)).unwrap();
            std::fs::set_permissions(&ro_src, std::fs::Permissions::from_mode(0o555)).unwrap();
            // Destination already exists: FD-relative staging cleanup must sweep read-only staged
            // tree inside trusted staging root cleanly while leaving `existing_b` untouched!
            assert!(disk.copy_path(&ro_src, &existing_b).is_err());
            assert_eq!(
                std::fs::read(existing_b.join("precious.txt")).unwrap(),
                b"must survive"
            );
            let _ = std::fs::set_permissions(&ro_src, std::fs::Permissions::from_mode(0o755));
            let _ = std::fs::set_permissions(&ro_nested, std::fs::Permissions::from_mode(0o755));
            assert!(
                std::fs::read_dir(root)
                    .unwrap()
                    .flatten()
                    .all(|e| !e.file_name().to_string_lossy().starts_with(".superapp-")),
                "trusted staging must leave zero `.superapp-*` artifacts inside destination dir"
            );

            // 8e. Execute+write-only (`0o300`, non-readable like TCC-protected `~/.Trash`) parent
            // directory still supports FD-pinned `move_if_id` and `replace_file` via `O_SEARCH`/`O_PATH`!
            let trash_like = root.join("exec_only_trash");
            std::fs::create_dir(&trash_like).unwrap();
            let item = trash_like.join("trashed.txt");
            std::fs::write(&item, b"from-trash").unwrap();
            let item_id = disk.file_id(&item).unwrap().unwrap();
            std::fs::set_permissions(&trash_like, std::fs::Permissions::from_mode(0o300)).unwrap();
            let restored = root.join("restored_from_exec_only.txt");
            let restore_res = disk.move_if_id(&item, &restored, item_id);
            let _ = std::fs::set_permissions(&trash_like, std::fs::Permissions::from_mode(0o700));
            restore_res.expect("move_if_id from non-readable 0o300 dir must succeed");
            assert_eq!(std::fs::read(&restored).unwrap(), b"from-trash");
        }

        // 9. FD-relative recursive copy handles nested trees including read-only source dirs & symlinks.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let tree = root.join("tree_src");
            let sub = tree.join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("a.txt"), b"hello fd").unwrap();
            std::os::unix::fs::symlink("a.txt", sub.join("link_a")).unwrap();
            std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
            let tree_dst = root.join("tree_dst");
            disk.copy_path(&tree, &tree_dst).unwrap();
            assert_eq!(std::fs::read(tree_dst.join("sub/a.txt")).unwrap(), b"hello fd");
            assert_eq!(
                std::fs::read_link(tree_dst.join("sub/link_a")).unwrap(),
                PathBuf::from("a.txt")
            );
            // Restore writable bit so tempdir cleanup succeeds cleanly.
            let _ = std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755));
            let _ = std::fs::set_permissions(tree_dst.join("sub"), std::fs::Permissions::from_mode(0o755));
        }
    }

    #[test]
    fn mem_disk_tracks_inodes_trash_and_empty_dir_removal() {
        let mem = MemDisk::new(true);
        let dir = mem.home_dir().join("Work");
        mem.make_dir(&dir).unwrap();
        let f = dir.join("spec.txt");
        mem.replace_file(&f, None, b"v2", true).unwrap();
        let id_before = mem.file_id(&f).unwrap().unwrap();
        let trashed = mem.trash(&f).unwrap();
        assert_eq!(mem.file_id(&f).unwrap(), None);
        assert_eq!(mem.file_id(&trashed).unwrap(), Some(id_before));
        mem.move_path(&trashed, &f).unwrap();
        assert_eq!(mem.file_id(&f).unwrap(), Some(id_before));
        assert!(mem.remove_empty_dir(&dir).unwrap_err().contains("not empty"));
        mem.permanent_delete(&f).unwrap();
        mem.remove_empty_dir(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn real_disk_separate_device_volume_discovery_and_untrusted_volume_refusal() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let tmp = tempfile::tempdir().expect("tempdir");
        let vol_root = tmp.path().join("fake_usb_vol");
        let sub_dir = vol_root.join("Photos");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::set_permissions(&vol_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let vol_dev = std::fs::metadata(&sub_dir).unwrap().dev();

        // 1. `discover_same_dev_volume_ancestors` returns ancestors ordered from volume root
        //    downward and never includes `/`.
        let ancestors = discover_same_dev_volume_ancestors(&sub_dir, vol_dev);
        assert!(!ancestors.is_empty());
        assert!(ancestors.iter().all(|p| p != Path::new("/")));
        assert_eq!(
            ancestors.last().unwrap(),
            &std::fs::canonicalize(&sub_dir).unwrap()
        );

        // 2. Separate-device simulation: pass ONLY the volume's own candidates (no global
        //    `$TMPDIR`/`$HOME` candidates) to `trusted_staging_root_from_candidates`!
        let disk = RealDisk::with_home(vol_root.clone());
        let vol_candidates = vec![vol_root.clone(), sub_dir.clone()];
        let stage = disk
            .trusted_staging_root_from_candidates(&vol_candidates, vol_dev, None, true)
            .expect("secure secondary volume must provision a verified TrustedStageRoot");
        assert!(
            stage.root_path.starts_with(std::fs::canonicalize(&vol_root).unwrap()),
            "staging root should be placed in the highest trusted volume ancestor, got: {}",
            stage.root_path.display()
        );
        // Subsequent write, copy, and undo-claim all succeed on that volume via the discovered root!
        let f = sub_dir.join("shot.txt");
        disk.replace_file(&f, None, b"raw-1", true).unwrap();
        disk.replace_file(&f, Some(b"raw-1"), b"raw-2", false).unwrap();
        let fid = disk.file_id(&f).unwrap().unwrap();
        let copy_dir = vol_root.join("Photos_copy");
        disk.copy_path(&sub_dir, &copy_dir).unwrap();
        assert_eq!(disk.read_file(&copy_dir.join("shot.txt"), 64).unwrap(), b"raw-2");
        let moved = vol_root.join("shot_moved.txt");
        disk.move_if_id(&f, &moved, fid).unwrap();
        assert_eq!(disk.read_file(&moved, 64).unwrap(), b"raw-2");

        // 3. Untrusted world-writable non-sticky volume STILL fails closed!
        let bad_vol = tmp.path().join("untrusted_0777_vol");
        let bad_child = bad_vol.join("sub");
        std::fs::create_dir_all(&bad_child).unwrap();
        std::fs::set_permissions(&bad_vol, std::fs::Permissions::from_mode(0o777)).unwrap();
        let err = disk
            .trusted_staging_root_from_candidates(&[bad_vol.clone(), bad_child.clone()], vol_dev, None, false)
            .err()
            .expect("world-writable non-sticky volume must fail closed");
        assert!(err.contains("no trusted private staging directory"));
        let _ = std::fs::set_permissions(&bad_vol, std::fs::Permissions::from_mode(0o700));
    }

    #[cfg(unix)]
    #[test]
    fn real_disk_copy_source_containing_staging_root_never_recurses() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().expect("tempdir");
        let src_home = tmp.path().join("src_home");
        let app_support = if cfg!(target_os = "macos") {
            src_home.join("Library/Application Support")
        } else {
            src_home.join(".local/share")
        };
        std::fs::create_dir_all(&app_support).unwrap();
        std::fs::set_permissions(&src_home, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&app_support, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(src_home.join("doc.txt"), b"important").unwrap();

        let disk = RealDisk::with_home(src_home.clone());
        // Seed a write so `disk` caches its durable `TrustedStageRoot` literally INSIDE `src_home`!
        disk.replace_file(&src_home.join("seed.txt"), None, b"seed", true)
            .unwrap();
        let cached_paths: Vec<PathBuf> = disk
            .staging_roots
            .lock()
            .unwrap()
            .values()
            .map(|r| r.root_path.clone())
            .collect();
        let canon_src = std::fs::canonicalize(&src_home).unwrap();
        assert!(
            cached_paths.iter().any(|p| p.starts_with(&canon_src)),
            "expected durable staging root to be cached inside src_home, got: {cached_paths:?}"
        );

        // Copying `src_home` itself MUST pick an external staging root outside `src_home`, skip
        // our cached staging root inode during traversal, and complete cleanly without recursion!
        let dst_copy = tmp.path().join("src_home_copy");
        disk.copy_path(&src_home, &dst_copy)
            .expect("copying directory containing cached staging root must succeed without recursing");
        assert_eq!(std::fs::read(dst_copy.join("doc.txt")).unwrap(), b"important");
        assert_eq!(std::fs::read(dst_copy.join("seed.txt")).unwrap(), b"seed");

        let copied_support = if cfg!(target_os = "macos") {
            dst_copy.join("Library/Application Support")
        } else {
            dst_copy.join(".local/share")
        };
        assert!(
            std::fs::read_dir(&copied_support)
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().starts_with(".superapp-stage-")),
            "copied tree must not contain any live `.superapp-stage-*` directory"
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_disk_refuses_copy_move_or_delete_of_ancestor_containing_nonempty_recovery_root() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().expect("tempdir");
        let work_root = tmp.path().join("work_root");
        let sub_root = work_root.join("inner_home");
        let app_support = if cfg!(target_os = "macos") {
            sub_root.join("Library/Application Support")
        } else {
            sub_root.join(".local/share")
        };
        std::fs::create_dir_all(&app_support).unwrap();
        std::fs::set_permissions(&work_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&sub_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&app_support, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Use `work_root` as home so `sub_root` is NOT itself a protected home root, allowing
        // us to test move/delete refusal strictly from the non-empty recovery root guard!
        let mut disk = RealDisk::with_home(sub_root.clone());
        disk.replace_file(&sub_root.join("seed.txt"), None, b"seed", true)
            .unwrap();
        let stage_root_path = disk
            .staging_roots
            .lock()
            .unwrap()
            .values()
            .next()
            .expect("cached staging root")
            .root_path
            .clone();
        assert!(stage_root_path.starts_with(std::fs::canonicalize(&sub_root).unwrap()));

        // Park a preserved recovery file inside the live staging root (as `FailedPreserved` does).
        let claim_dir = stage_root_path.join("claim-recovery-1");
        std::fs::create_dir(&claim_dir).unwrap();
        let precious = claim_dir.join("precious.txt");
        std::fs::write(&precious, b"must-survive").unwrap();

        // Point `disk.home` to a sibling so `sub_root` isn't blocked by `is_protected_root_or_home`.
        disk.home = tmp.path().join("other_home");

        // 1. Copy, move (including EXDEV copy+delete precondition), and permanent_delete of any
        //    ancestor containing the non-empty recovery root MUST fail closed!
        let copy_dst = tmp.path().join("sub_copy");
        let err_copy = disk.copy_path(&sub_root, &copy_dst).unwrap_err();
        assert!(err_copy.contains("preserved recovery files"), "got: {err_copy}");
        assert!(!copy_dst.exists());

        let move_dst = tmp.path().join("sub_moved");
        let err_move = disk.move_path(&sub_root, &move_dst).unwrap_err();
        assert!(err_move.contains("preserved recovery files"), "got: {err_move}");
        assert!(!move_dst.exists());

        let err_del = disk.permanent_delete(&sub_root).unwrap_err();
        assert!(err_del.contains("preserved recovery files"), "got: {err_del}");
        assert_eq!(std::fs::read(&precious).unwrap(), b"must-survive");

        // 2. Traversal-time check (`copy_tree_at`) ALSO refuses a non-empty cached staging root
        //    even if it became non-empty after pre-checks!
        let c_work = std::ffi::CString::new(work_root.to_str().unwrap()).unwrap();
        let c_sub = std::ffi::CString::new("inner_home").unwrap();
        let c_tmp = std::ffi::CString::new(tmp.path().to_str().unwrap()).unwrap();
        let c_direct_dst = std::ffi::CString::new("direct_traversal_dst").unwrap();
        let src_pfd = open_dir_for_at_ops(&c_work);
        let dst_pfd = open_dir_for_at_ops(&c_tmp);
        assert!(src_pfd >= 0 && dst_pfd >= 0);
        let mut ctx = CopyTreeCtx {
            active_stage_ids: Vec::new(),
            cached_stage_ids: disk.cached_staging_root_ids(),
            cancel: None,
        };
        let trav_err = copy_tree_at(src_pfd, &c_sub, dst_pfd, &c_direct_dst, &mut ctx, 0)
            .unwrap_err()
            .to_string();
        unsafe {
            libc::close(src_pfd);
            libc::close(dst_pfd);
        }
        assert!(
            trav_err.contains("preserved recovery files"),
            "traversal must refuse non-empty recovery root, got: {trav_err}"
        );
        let _ = std::fs::remove_dir_all(tmp.path().join("direct_traversal_dst"));
        assert_eq!(std::fs::read(&precious).unwrap(), b"must-survive");

        // 3. Once the preserved file is recovered & cleaned up, copying succeeds cleanly!
        std::fs::remove_file(&precious).unwrap();
        std::fs::remove_dir(&claim_dir).unwrap();
        disk.copy_path(&sub_root, &copy_dst)
            .expect("copy must succeed once recovery root is empty");
        assert_eq!(std::fs::read(copy_dst.join("seed.txt")).unwrap(), b"seed");
    }

    #[cfg(unix)]
    #[test]
    fn real_disk_non_isolated_fs_fallback_supports_copy_and_write_safely() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("fat_or_fuse_vol");
        std::fs::create_dir(&root).unwrap();

        let mut disk = RealDisk::with_home(root.clone());
        disk.force_non_isolated_fs_for_test = true;

        // 1. Exclusive create & FD-pinned in-place overwrite (with truncation + expected_original
        //    check + symlink refusal) work cleanly with zero public temp files or unlinkat!
        let f = root.join("note.txt");
        disk.replace_file(&f, None, b"version-one-long", true).unwrap();
        assert!(
            disk.replace_file(&f, None, b"dup", true)
                .unwrap_err()
                .contains("already exists")
        );
        assert!(
            disk.replace_file(&f, Some(b"stale"), b"bad", false)
                .unwrap_err()
                .contains("changed on disk")
        );
        let fid_before = disk.file_id(&f).unwrap().unwrap();
        disk.replace_file(&f, Some(b"version-one-long"), b"v2", false)
            .unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"v2");
        assert_eq!(
            disk.file_id(&f).unwrap().unwrap(),
            fid_before,
            "FD-pinned in-place update must target exact original inode"
        );

        let sym = root.join("link.txt");
        std::os::unix::fs::symlink(&f, &sym).unwrap();
        assert!(
            disk.replace_file(&sym, None, b"pwned", false)
                .unwrap_err()
                .contains("symbolic link")
        );
        assert_eq!(std::fs::read(&f).unwrap(), b"v2");

        // 2. Non-destructive direct FD-relative copy works for trees & refuses existing destination!
        let src_dir = root.join("album");
        std::fs::create_dir(&src_dir).unwrap();
        std::fs::write(src_dir.join("pic.bin"), b"pixels").unwrap();
        let dst_dir = root.join("album_copy");
        disk.copy_path(&src_dir, &dst_dir).unwrap();
        assert_eq!(std::fs::read(dst_dir.join("pic.bin")).unwrap(), b"pixels");

        let existing = root.join("existing_dir");
        std::fs::create_dir(&existing).unwrap();
        std::fs::write(existing.join("keep.txt"), b"keep").unwrap();
        assert!(disk.copy_path(&src_dir, &existing).is_err());
        assert_eq!(std::fs::read(existing.join("keep.txt")).unwrap(), b"keep");

        // 3. Identity-verified undo claim fails closed with a non-retryable capability error so
        //    Undo never gets stuck blocking other volumes, and `undo_claim_supported_for_path`
        //    reports `false` so UI disables Undo upfront!
        assert!(!disk.undo_claim_supported_for_path(&f));
        let err = disk
            .move_if_id(&f, &root.join("renamed.txt"), fid_before)
            .unwrap_err();
        assert!(err.to_string().contains("unavailable on this filesystem"));
        assert!(err.is_terminal_identity_mismatch());
        assert_eq!(std::fs::read(&f).unwrap(), b"v2");

        // 4. Partial-write failure (simulated ENOSPC after writing prefix bytes) MUST roll back
        //    to exact original bytes + length on the pinned FD!
        let c_root = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        let c_name = std::ffi::CString::new("note.txt").unwrap();
        let pfd = open_dir_for_at_ops(&c_root);
        assert!(pfd >= 0);
        disk.replace_file(&f, Some(b"v2"), b"original-valuable-data", false)
            .unwrap();
        let orig_id = (fid_before.dev, fid_before.ino);
        let err_restore = disk
            .replace_file_in_place_with_hooks(
                InPlaceTarget {
                    pfd,
                    c_name: &c_name,
                    path: &f,
                    orig_id,
                },
                None,
                b"CORRUPT-LONGER-PAYLOAD-THAT-HITS-ENOSPC",
                sync_backup_dirs,
                |file, data| {
                    file.write_all(&data[..7])?;
                    Err(std::io::Error::from_raw_os_error(libc::ENOSPC))
                },
                |file, orig| file.write_all(orig),
            )
            .unwrap_err();
        assert!(
            err_restore.contains("original file restored"),
            "expected rollback message, got: {err_restore}"
        );
        assert_eq!(
            std::fs::read(&f).unwrap(),
            b"original-valuable-data",
            "failed partial write must restore exact original content"
        );

        // 5. Backup-directory fsync failure MUST fail closed BEFORE modifying a single byte of
        //    the target file (and clean up the unused backup)!
        let err_dir_sync = disk
            .replace_file_in_place_with_hooks(
                InPlaceTarget {
                    pfd,
                    c_name: &c_name,
                    path: &f,
                    orig_id,
                },
                None,
                b"MUST-NEVER-BE-WRITTEN",
                |_root| Err(std::io::Error::from_raw_os_error(libc::EIO)),
                |file, data| file.write_all(data),
                |file, orig| file.write_all(orig),
            )
            .unwrap_err();
        assert!(
            err_dir_sync.contains("sync durable backup directory"),
            "expected dir-sync refusal, got: {err_dir_sync}"
        );
        assert_eq!(
            std::fs::read(&f).unwrap(),
            b"original-valuable-data",
            "target must remain completely untouched when backup dir fsync fails"
        );

        // 6. Double failure (mid-write EIO AND rollback EIO, e.g. USB stick unplugged!) MUST
        //    keep the durable synced backup untouched in our app-isolated directory and report its
        //    exact recovery path!
        let err_preserved = disk
            .replace_file_in_place_with_hooks(
                InPlaceTarget {
                    pfd,
                    c_name: &c_name,
                    path: &f,
                    orig_id,
                },
                None,
                b"UNPLUGGED-MID-WRITE",
                sync_backup_dirs,
                |file, data| {
                    file.write_all(&data[..4])?;
                    Err(std::io::Error::from_raw_os_error(libc::EIO))
                },
                |_file, _orig| Err(std::io::Error::from_raw_os_error(libc::EIO)),
            )
            .unwrap_err();
        unsafe {
            libc::close(pfd);
        }
        let marker = "original file preserved at ";
        let idx = err_preserved
            .find(marker)
            .unwrap_or_else(|| panic!("expected preserved backup path in error, got: {err_preserved}"));
        let backup_path_str = err_preserved[idx + marker.len()..].trim_end_matches(')');
        let backup_path = PathBuf::from(backup_path_str);
        assert_eq!(
            std::fs::read(&backup_path).unwrap(),
            b"original-valuable-data",
            "durable backup copy must preserve exact original content when rollback fails"
        );
        let _ = std::fs::remove_file(&backup_path);

        // 7. Strictly durable backup root MUST NOT reuse a cached `$TMPDIR`/`/tmp` staging root
        //    and MUST fail closed when only temp directories exist!
        let temp_home_disk = RealDisk::with_home(std::env::temp_dir());
        let temp_probe_dir = tempfile::tempdir().expect("tempdir");
        // Populate `staging_roots` with a temp staging root on the same st_dev.
        let temp_file = temp_probe_dir.path().join("probe.txt");
        temp_home_disk.replace_file(&temp_file, None, b"ok", true).unwrap();
        assert!(!temp_home_disk.staging_roots.lock().unwrap().is_empty());
        let durable_err = temp_home_disk
            .open_durable_backup_staging_root()
            .err()
            .expect("durable backup must refuse temp directories and never reuse cached temp staging roots");
        assert!(durable_err.contains("no durable isolated backup directory"));

        // 8. `open_verified_trusted_base` traverses execute-only (`0o111`, non-readable, like
        //    Android `/data/user` and `/storage/emulated`) intermediate directories via
        //    `O_EXEC`/`O_PATH` to reach an owner-`0o700` base directory!
        {
            use std::os::unix::fs::PermissionsExt;
            let exec_parent = tmp.path().join("exec_only_parent");
            let inner_base = exec_parent.join("app_files");
            std::fs::create_dir_all(&inner_base).unwrap();
            std::fs::set_permissions(&inner_base, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(&exec_parent, std::fs::Permissions::from_mode(0o111)).unwrap();
            let opened = open_verified_trusted_base(&inner_base);
            let _ = std::fs::set_permissions(&exec_parent, std::fs::Permissions::from_mode(0o700));
            assert!(
                opened.is_some(),
                "open_verified_trusted_base must traverse execute-only 0o111 intermediate dirs"
            );
        }

        // 9. Android private-data recovery dir semantics & parent-directory fsync durability:
        //    - `create_and_sync_recovery_base_with_hook` creates a `0o700` subdir under a `0o751`
        //      app dir and FAILS CLOSED if syncing the parent directory returns EIO!
        //    - When parent sync succeeds, the created `0o700` dir passes `open_verified_trusted_base`.
        //    - `android_internal_app_dir_mode_ok` accepts Android `ContextImpl.getFilesDir()` `0o771`
        //      ONLY when `gid == egid` (app's private sandbox group), and rejects foreign gids or `o+w`.
        {
            use std::os::unix::fs::PermissionsExt;
            let pkg_dir = tmp.path().join("android_pkg_dir");
            std::fs::create_dir_all(&pkg_dir).unwrap();
            std::fs::set_permissions(&pkg_dir, std::fs::Permissions::from_mode(0o751)).unwrap();

            // Parent directory fsync failure MUST fail closed so no backup is written into an
            // unsynced recovery directory link!
            let sync_fail = create_and_sync_recovery_base_with_hook(
                &pkg_dir,
                "superapp_recovery_fail",
                |_pfd| Err(std::io::Error::from_raw_os_error(libc::EIO)),
            );
            assert!(
                sync_fail.is_none(),
                "create_and_sync_recovery_base_with_hook must fail closed on parent fsync error"
            );

            // Successful parent fsync creates a `0o700` subdir that passes trusted-base verification.
            let synced_parent = std::sync::atomic::AtomicBool::new(false);
            let recovery_dir = create_and_sync_recovery_base_with_hook(
                &pkg_dir,
                "superapp_recovery",
                |pfd| {
                    synced_parent.store(true, Ordering::SeqCst);
                    fsync_dir_fd(pfd)
                },
            )
            .expect("parent-synced 0o700 recovery base must succeed");
            assert!(synced_parent.load(Ordering::SeqCst));
            assert_eq!(
                std::fs::symlink_metadata(&recovery_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert!(
                open_verified_trusted_base(&recovery_dir).is_some(),
                "0o700 Rust-owned subdir under 0o751 app dir must pass trusted-base verification"
            );
            assert!(android_internal_app_dir_mode_ok(10123, 10123, 10123, 10123, 0o771));
            assert!(android_internal_app_dir_mode_ok(10123, 10123, 10123, 10123, 0o700));
            assert!(!android_internal_app_dir_mode_ok(10123, 9999, 10123, 10123, 0o771));
            assert!(!android_internal_app_dir_mode_ok(10123, 10123, 10123, 10123, 0o773));
            assert!(!android_internal_app_dir_mode_ok(10123, 10123, 10123, 10123, 0o777));
            assert!(!android_internal_app_dir_mode_ok(10124, 10123, 10123, 10123, 0o771));
        }
    }
}
