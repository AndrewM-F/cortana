//! Process shutdown signals (Ctrl-C, and SIGTERM on Unix).

/// Signal listeners installed once and kept for the life of a loop.
///
/// Creating a fresh listener on every `select!` pass loses a signal that
/// arrives while no listener exists (between passes): once tokio owns the
/// signal it no longer terminates the process, and a new listener only sees
/// later deliveries. Holding the listeners here keeps every delivery queued,
/// and [`ShutdownSignal::recv`] is cancel-safe, so it can sit in a `select!`
/// arm that loses to another branch.
pub struct ShutdownSignal {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(windows)]
    ctrl_c: tokio::signal::windows::CtrlC,
}

impl ShutdownSignal {
    /// Installs the listeners. Must be called from within a tokio runtime.
    pub fn install() -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                interrupt: signal(SignalKind::interrupt())?,
                terminate: signal(SignalKind::terminate())?,
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                ctrl_c: tokio::signal::windows::ctrl_c()?,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Ok(Self {})
        }
    }

    /// Waits for the next shutdown signal. Cancel-safe.
    pub async fn recv(&mut self) {
        #[cfg(unix)]
        {
            tokio::select! {
                _ = self.interrupt.recv() => {}
                _ = self.terminate.recv() => {}
            }
        }
        #[cfg(windows)]
        {
            self.ctrl_c.recv().await;
        }
        #[cfg(not(any(unix, windows)))]
        {
            std::future::pending::<()>().await;
        }
    }
}

/// Resolves on the first shutdown signal. When the listeners cannot be
/// installed it logs a warning and never resolves, so the caller keeps
/// running instead of shutting down at once.
pub async fn shutdown_signal() {
    match ShutdownSignal::install() {
        Ok(mut signal) => signal.recv().await,
        Err(error) => {
            tracing::warn!(%error, "could not install shutdown signal handlers");
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_signal_delivered_between_polls_is_not_lost() {
        let mut signal = ShutdownSignal::install().expect("install");
        // Deliver SIGTERM while nothing is polling the listener, as happens
        // while the supervisor runs a health tick.
        // SAFETY: tokio has replaced SIGTERM's default disposition above.
        unsafe {
            libc::kill(libc::getpid(), libc::SIGTERM);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), signal.recv())
            .await
            .expect("the queued SIGTERM is delivered");
    }
}
