//! Isolated side effects and deterministic virtual clock for testability.
//!
//! Nothing inside `superapp-core` touches OS clipboards, disks, timers, or
//! networks directly. Every external interaction is emitted as an `Effect`
//! into an inspectable `EffectLog` so:
//! - Production shells execute effects against the OS cleanly.
//! - Users can always inspect, filter, copy, or retry every emitted effect in
//!   the dedicated **Effects** system panel (`system.effects`).
//! - Tests and headless runs verify effects deterministically.

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Effect {
    CopyToClipboard {
        label: String,
        text: String,
    },
    SendMail {
        to: String,
        subject: String,
        body: String,
    },
    SaveNote {
        note_id: String,
        title: String,
        bytes: usize,
    },
    ArchiveThreads {
        thread_ids: Vec<String>,
    },
    DeleteFiles {
        paths: Vec<String>,
    },
    SyncWorkspace {
        service: String,
        detail: String,
    },
    QuitApp,
}

impl Effect {
    pub fn kind_code(&self) -> &'static str {
        match self {
            Effect::CopyToClipboard { .. } => "clipboard.copy",
            Effect::SendMail { .. } => "mail.send",
            Effect::SaveNote { .. } => "note.save",
            Effect::ArchiveThreads { .. } => "mail.archive",
            Effect::DeleteFiles { .. } => "files.delete",
            Effect::SyncWorkspace { .. } => "system.sync",
            Effect::QuitApp => "system.quit",
        }
    }

    pub fn category(&self) -> &'static str {
        match self {
            Effect::CopyToClipboard { .. } => "clipboard",
            Effect::SendMail { .. } | Effect::ArchiveThreads { .. } => "mail",
            Effect::SaveNote { .. } => "note",
            Effect::DeleteFiles { .. } => "files",
            Effect::SyncWorkspace { .. } | Effect::QuitApp => "system",
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Effect::CopyToClipboard { label, .. } => format!("Copy · {}", label),
            Effect::SendMail { to, subject, .. } => format!("Send mail → {} · {}", to, subject),
            Effect::SaveNote { title, bytes, .. } => format!("Save note · {} ({} B)", title, bytes),
            Effect::ArchiveThreads { thread_ids } => {
                format!("Archive {} thread(s)", thread_ids.len())
            }
            Effect::DeleteFiles { paths } => format!("Delete {} file(s)", paths.len()),
            Effect::SyncWorkspace { service, .. } => format!("Sync · {}", service),
            Effect::QuitApp => "Quit application".into(),
        }
    }

    pub fn subtitle(&self) -> String {
        match self {
            Effect::CopyToClipboard { text, .. } => {
                let first = text.lines().next().unwrap_or("");
                let clipped: String = first.chars().take(72).collect();
                format!("{} ({} chars)", clipped, text.chars().count())
            }
            Effect::SendMail { body, .. } => {
                let first = body.lines().next().unwrap_or("");
                first.chars().take(80).collect()
            }
            Effect::SaveNote { note_id, bytes, .. } => {
                format!("note_id={} · {} bytes persisted", note_id, bytes)
            }
            Effect::ArchiveThreads { thread_ids } => thread_ids.join(", "),
            Effect::DeleteFiles { paths } => paths.join(", "),
            Effect::SyncWorkspace { detail, .. } => detail.clone(),
            Effect::QuitApp => "Terminate desktop process".into(),
        }
    }

    pub fn payload_text(&self) -> String {
        match self {
            Effect::CopyToClipboard { label, text } => {
                format!("kind: clipboard.copy\nlabel: {}\nbytes: {}\n\n{}", label, text.len(), text)
            }
            Effect::SendMail { to, subject, body } => {
                format!("kind: mail.send\nto: {}\nsubject: {}\n\n{}", to, subject, body)
            }
            Effect::SaveNote {
                note_id,
                title,
                bytes,
            } => format!(
                "kind: note.save\nnote_id: {}\ntitle: {}\nbytes: {}",
                note_id, title, bytes
            ),
            Effect::ArchiveThreads { thread_ids } => {
                format!("kind: mail.archive\nthreads:\n- {}", thread_ids.join("\n- "))
            }
            Effect::DeleteFiles { paths } => {
                format!("kind: files.delete\npaths:\n- {}", paths.join("\n- "))
            }
            Effect::SyncWorkspace { service, detail } => {
                format!("kind: system.sync\nservice: {}\ndetail: {}", service, detail)
            }
            Effect::QuitApp => "kind: system.quit".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EffectStatus {
    Applied,
    Failed(String),
}

impl EffectStatus {
    pub fn is_failed(&self) -> bool {
        matches!(self, EffectStatus::Failed(_))
    }

    pub fn badge_label(&self) -> &'static str {
        match self {
            EffectStatus::Applied => "ok",
            EffectStatus::Failed(_) => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EffectRecord {
    pub id: u64,
    pub kind: String,
    pub category: String,
    pub summary: String,
    pub subtitle: String,
    pub status: EffectStatus,
    pub effect: Effect,
}

#[derive(Clone, Debug, Default)]
pub struct EffectLog {
    pending: Vec<Effect>,
    recorded: Vec<Effect>,
    records: Vec<EffectRecord>,
    next_id: u64,
}

impl EffectLog {
    pub fn push(&mut self, effect: Effect) -> u64 {
        self.push_with_status(effect, EffectStatus::Applied)
    }

    pub fn push_with_status(&mut self, effect: Effect, status: EffectStatus) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let record = EffectRecord {
            id,
            kind: effect.kind_code().into(),
            category: effect.category().into(),
            summary: effect.summary(),
            subtitle: effect.subtitle(),
            status: status.clone(),
            effect: effect.clone(),
        };
        self.records.push(record);
        self.recorded.push(effect.clone());
        if !status.is_failed() {
            self.pending.push(effect);
        }
        id
    }

    pub fn retry(&mut self, id: u64) -> Option<Effect> {
        let rec = self.records.iter_mut().find(|r| r.id == id)?;
        rec.status = EffectStatus::Applied;
        let eff = rec.effect.clone();
        self.pending.push(eff.clone());
        Some(eff)
    }

    pub fn retry_all_failed(&mut self) -> usize {
        let mut count = 0;
        for rec in &mut self.records {
            if rec.status.is_failed() {
                rec.status = EffectStatus::Applied;
                self.pending.push(rec.effect.clone());
                count += 1;
            }
        }
        count
    }

    /// Drains newly emitted effects for the host shell (macOS/Android/test runner) to execute.
    pub fn drain_pending(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.pending)
    }

    /// Full raw history of every effect emitted during this session (for assertions & inspection).
    pub fn recorded(&self) -> &[Effect] {
        &self.recorded
    }

    /// Structured history of all effects for the dedicated Effects system panel.
    pub fn records(&self) -> &[EffectRecord] {
        &self.records
    }

    pub fn record_by_id(&self, id: u64) -> Option<&EffectRecord> {
        self.records.iter().find(|r| r.id == id)
    }

    pub fn failed_count(&self) -> usize {
        self.records.iter().filter(|r| r.status.is_failed()).count()
    }
}

/// Deterministic clock abstraction so animations, timestamps, and headless scripts
/// never depend on wall-clock flakiness.
pub trait Clock {
    fn now_ms(&self) -> u64;
}

#[derive(Clone, Debug, Default)]
pub struct FakeClock {
    now_ms: u64,
}

impl FakeClock {
    pub fn new(start_ms: u64) -> Self {
        Self { now_ms: start_ms }
    }

    pub fn advance_ms(&mut self, delta: u64) {
        self.now_ms = self.now_ms.saturating_add(delta);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now_ms
    }
}
