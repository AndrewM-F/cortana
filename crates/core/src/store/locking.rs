//! Mutex helpers for the store's SQLite connections.
//!
//! A panic while a connection mutex is held poisons it. Every later
//! `lock().expect(..)` then panics too, so one bad request took the whole
//! store down until a restart. The data behind these mutexes stays usable
//! after a panic: SQLite keeps each statement atomic, and the only state a
//! panic can leave half-finished is an open transaction, which recovery rolls
//! back. Recovery logs the incident once and clears the poison flag.

use std::sync::{
    Mutex, MutexGuard, TryLockError,
    atomic::{AtomicUsize, Ordering},
};

use rusqlite::Connection;

/// Run `work` on tokio's blocking pool when the caller is on a runtime
/// thread, so a buffered-ledger flush (a SQLite write transaction) never
/// stalls an async worker; without a runtime (CLI, sync) run it inline.
pub(super) fn off_async_worker(work: impl FnOnce() + Send + 'static) {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => drop(handle.spawn_blocking(work)),
        Err(_) => work(),
    }
}

/// State behind a store mutex that can be made consistent again after a
/// panic poisoned its lock.
pub trait RecoverAfterPanic {
    /// Restore invariants a panic may have broken mid-update.
    fn recover_after_panic(&mut self, name: &'static str);
}

impl RecoverAfterPanic for Connection {
    fn recover_after_panic(&mut self, name: &'static str) {
        // A `Transaction` rolls back when it is dropped during unwinding, but
        // an explicit `BEGIN` run through `execute_batch` has no guard.
        if !self.is_autocommit()
            && let Err(error) = self.execute_batch("ROLLBACK")
        {
            tracing::error!(
                connection = name,
                %error,
                "could not roll back the transaction left open by a panic"
            );
        }
    }
}

/// Lock `mutex`, recovering it if a panic poisoned it.
pub fn lock_recovering<'a, T: RecoverAfterPanic>(
    mutex: &'a Mutex<T>,
    name: &'static str,
) -> MutexGuard<'a, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => recover(mutex, poisoned.into_inner(), name),
    }
}

fn recover<'a, T: RecoverAfterPanic>(
    mutex: &'a Mutex<T>,
    mut guard: MutexGuard<'a, T>,
    name: &'static str,
) -> MutexGuard<'a, T> {
    tracing::error!(
        connection = name,
        "a panic poisoned this store lock; rolling back and continuing"
    );
    guard.recover_after_panic(name);
    mutex.clear_poison();
    guard
}

/// A fixed set of read-only connections, so concurrent reads (search,
/// document detail, graph pages) run in parallel under WAL instead of
/// queueing on one mutex or behind sync writes on the writer connection.
pub(super) struct ReadPool {
    connections: Box<[Mutex<Connection>]>,
    next: AtomicUsize,
}

impl ReadPool {
    pub(super) fn new(connections: Vec<Connection>) -> Self {
        assert!(!connections.is_empty(), "read pool needs a connection");
        Self {
            connections: connections.into_iter().map(Mutex::new).collect(),
            next: AtomicUsize::new(0),
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.connections.len()
    }

    /// Every connection in the pool, locked, for tests that must instrument
    /// or occupy all readers.
    #[cfg(test)]
    pub(super) fn hold_all(&self) -> Vec<MutexGuard<'_, Connection>> {
        self.connections
            .iter()
            .map(|mutex| lock_recovering(mutex, "store reader"))
            .collect()
    }

    /// An idle connection if there is one, else wait for one in rotation.
    pub(super) fn acquire(&self) -> MutexGuard<'_, Connection> {
        let start = self.next.fetch_add(1, Ordering::Relaxed) % self.connections.len();
        for offset in 0..self.connections.len() {
            let mutex = &self.connections[(start + offset) % self.connections.len()];
            match mutex.try_lock() {
                Ok(guard) => return guard,
                Err(TryLockError::Poisoned(poisoned)) => {
                    return recover(mutex, poisoned.into_inner(), "store reader");
                }
                Err(TryLockError::WouldBlock) => {}
            }
        }
        lock_recovering(&self.connections[start], "store reader")
    }
}

/// Read connections in the pool. Two lets a read run while another read and
/// the writer are busy (sync no longer starves search, or the reverse). More
/// did not help: on a 5k-chunk store, four concurrent vector scans finished
/// later with four readers than with two, because SQLite's shared WAL-index
/// and page-cache bookkeeping serialise them anyway.
pub(super) fn read_pool_size() -> usize {
    2
}
