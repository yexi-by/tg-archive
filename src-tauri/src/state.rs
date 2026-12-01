use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;

use crate::db::{Store, default_db_path};
use crate::discovery::ProcessGuard;
use crate::error::{AppError, AppResult};
use crate::telegram::tdata_bridge::PasscodeVault;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTaskKind {
    Sync,
    Export,
}

impl ActiveTaskKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sync => "会话同步",
            Self::Export => "批量导出",
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveTaskEntry {
    task_id: u64,
    kind: ActiveTaskKind,
    cancel: CancellationToken,
}

/// RAII guard that clears the active task slot when dropped, provided the slot
/// still holds the matching `task_id`.
pub struct ActiveTaskGuard {
    task_id: u64,
    slot: Arc<Mutex<Option<ActiveTaskEntry>>>,
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .as_ref()
            .is_some_and(|entry| entry.task_id == self.task_id)
        {
            *guard = None;
        }
    }
}

/// Shared Tauri application state holding the SQLite store, in-memory passcode
/// vault, process guard, and single active sync/export task coordinator.
pub struct AppState {
    pub store: Arc<Store>,
    pub passcode_vault: Arc<PasscodeVault>,
    pub process_guard: Arc<ProcessGuard>,
    active_task: Arc<Mutex<Option<ActiveTaskEntry>>>,
    next_task_id: AtomicU64,
}

impl AppState {
    pub fn from_default_db() -> AppResult<Self> {
        let db_path = default_db_path()?;
        let store = Store::open(&db_path)?;
        Ok(Self::with_store(store))
    }

    pub fn with_store(store: Store) -> Self {
        Self {
            store: Arc::new(store),
            passcode_vault: Arc::new(PasscodeVault::new()),
            process_guard: Arc::new(ProcessGuard::new()),
            active_task: Arc::new(Mutex::new(None)),
            next_task_id: AtomicU64::new(1),
        }
    }

    /// Attempts to register a new active task. Fails if another sync or export
    /// task is currently running.
    pub fn try_begin_task(
        &self,
        kind: ActiveTaskKind,
    ) -> AppResult<(ActiveTaskGuard, CancellationToken)> {
        let mut guard = self
            .active_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard.as_ref() {
            return Err(AppError::InvalidInput(format!(
                "当前已有{}任务正在执行，请等待完成或先取消当前任务",
                existing.kind.label()
            )));
        }

        let task_id = self.next_task_id.fetch_add(1, Ordering::Relaxed);
        let cancel = CancellationToken::new();
        *guard = Some(ActiveTaskEntry {
            task_id,
            kind,
            cancel: cancel.clone(),
        });

        Ok((
            ActiveTaskGuard {
                task_id,
                slot: Arc::clone(&self.active_task),
            },
            cancel,
        ))
    }

    /// Cancels the currently active sync/export task, if any. Idempotent.
    pub fn cancel_active_task(&self) -> bool {
        let guard = self
            .active_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = guard.as_ref() {
            entry.cancel.cancel();
            true
        } else {
            false
        }
    }

    pub fn active_task_kind(&self) -> Option<ActiveTaskKind> {
        let guard = self
            .active_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_ref().map(|entry| entry.kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_task_guard_prevents_overlap_and_cancel_is_idempotent() {
        let state = AppState::with_store(Store::open_in_memory().expect("in-memory store"));

        assert_eq!(state.active_task_kind(), None);
        assert!(!state.cancel_active_task());

        let (guard1, token1) = state
            .try_begin_task(ActiveTaskKind::Export)
            .expect("first export task should acquire slot");
        assert_eq!(state.active_task_kind(), Some(ActiveTaskKind::Export));
        assert!(!token1.is_cancelled());

        let overlap_sync = state.try_begin_task(ActiveTaskKind::Sync);
        assert!(matches!(overlap_sync, Err(AppError::InvalidInput(_))));
        let overlap_export = state.try_begin_task(ActiveTaskKind::Export);
        assert!(matches!(overlap_export, Err(AppError::InvalidInput(_))));

        assert!(state.cancel_active_task());
        assert!(token1.is_cancelled());
        // Calling cancel again while task is unwinding remains safe and idempotent.
        assert!(state.cancel_active_task());

        drop(guard1);
        assert_eq!(state.active_task_kind(), None);
        assert!(!state.cancel_active_task());

        let (guard2, token2) = state
            .try_begin_task(ActiveTaskKind::Sync)
            .expect("new sync task should acquire slot after drop");
        assert_eq!(state.active_task_kind(), Some(ActiveTaskKind::Sync));
        assert!(!token2.is_cancelled());
        drop(guard2);
        assert_eq!(state.active_task_kind(), None);
    }
}
