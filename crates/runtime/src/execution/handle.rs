use tokio::{sync::watch, task::AbortHandle};
use wasmtime::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Exited(u32),
    Cancelled,
    Failed,
}

/// Sole owner of a running command. Waiting never extends its lifetime.
pub(crate) struct Handle {
    abort: AbortHandle,
    status: watch::Receiver<Option<Outcome>>,
}

impl Handle {
    pub(crate) fn launch(command: impl Future<Output = Result<u32>> + Send + 'static) -> Self {
        let (send, status) = watch::channel(None);
        let running = tokio::spawn(command);
        let abort = running.abort_handle();
        tokio::spawn(async move {
            let outcome = match running.await {
                Ok(Ok(code)) => Outcome::Exited(code),
                Err(error) if error.is_cancelled() => Outcome::Cancelled,
                Ok(Err(error)) => {
                    eprintln!("WASI task failed: {error:#}");
                    Outcome::Failed
                }
                Err(error) => {
                    eprintln!("WASI task runner failed: {error:#}");
                    Outcome::Failed
                }
            };
            let _ = send.send(Some(outcome));
        });
        Self { abort, status }
    }

    pub(crate) fn cancel(&self) {
        self.abort.abort();
    }

    // Clone only the receiver so the caller can release its store before awaiting.
    pub(crate) fn wait(&self) -> impl Future<Output = Result<Outcome>> + use<> {
        let mut status = self.status.clone();
        async move { Ok(status.wait_for(Option::is_some).await?.unwrap()) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::pending, time::Duration};
    use tokio::time::timeout;

    #[tokio::test]
    async fn completion_survives_late_cancel() -> Result<()> {
        let handle = Handle::launch(async { Ok(7) });
        assert_eq!(handle.wait().await?, Outcome::Exited(7));
        handle.cancel();
        assert_eq!(handle.wait().await?, Outcome::Exited(7));
        Ok(())
    }

    #[tokio::test]
    async fn command_errors_are_not_exit_codes() -> Result<()> {
        let handle = Handle::launch(async { wasmtime::bail!("command failed") });
        assert_eq!(handle.wait().await?, Outcome::Failed);
        assert_eq!(handle.wait().await?, Outcome::Failed);
        Ok(())
    }

    #[tokio::test]
    async fn wait_can_be_repeated_after_cancel() -> Result<()> {
        let handle = Handle::launch(pending());
        let waiting = handle.wait();
        handle.cancel();
        handle.cancel();
        assert_eq!(
            timeout(Duration::from_secs(1), waiting).await??,
            Outcome::Cancelled
        );
        assert_eq!(handle.wait().await?, Outcome::Cancelled);
        Ok(())
    }
}
