//! Isolated side effects and deterministic virtual clock for testability.
//!
//! Nothing inside `superapp-core` touches OS clipboards, disks, timers, or
//! networks directly. Every external interaction is emitted as an `Effect`
//! into an inspectable log so production shells execute them against the OS
//! while tests and headless runs verify them deterministically.

#[derive(Clone, Debug, PartialEq, Eq)]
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
    QuitApp,
}

#[derive(Clone, Debug, Default)]
pub struct EffectLog {
    pending: Vec<Effect>,
    recorded: Vec<Effect>,
}

impl EffectLog {
    pub fn push(&mut self, effect: Effect) {
        self.recorded.push(effect.clone());
        self.pending.push(effect);
    }

    /// Drains newly emitted effects for the host shell (macOS/Android/test runner) to execute.
    pub fn drain_pending(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.pending)
    }

    /// Full history of every effect emitted during this session (for assertions & inspection).
    pub fn recorded(&self) -> &[Effect] {
        &self.recorded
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
