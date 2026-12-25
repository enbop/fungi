use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context as PollContext, Poll},
};

use bytes::BytesMut;
use tokio::{
    io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf},
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    task::AbortHandle,
};
use wasmtime::{
    AsContextMut, Result, StoreContextMut,
    component::{
        Accessor, Destination, HasSelf, Linker, Resource, ResourceTable, Source, StreamConsumer,
        StreamProducer, StreamReader, StreamResult,
    },
};
use wasmtime_wasi::{
    WasiCtx, WasiView,
    cli::{AsyncStdinStream, AsyncStdoutStream, StdoutStream},
    filesystem::WasiFilesystemCtx,
    p2::{OutputStream, StreamError},
};

mod command;
mod loader;
use command::run_command;
use loader::Loader;

const CHUNK: usize = 4096;

mod bindings {
    wasmtime::component::bindgen!({
        path: "wit", world: "task-host",
        imports: { "fungi:runtime/tasks.spawn": store | trappable, default: trappable },
        with: {
            "fungi:runtime/tasks.task": super::Task,
        },
    });
}
use bindings::fungi::runtime::tasks::{self, ExitStatus, Spawned};
use tasks::SpawnError;

const MAX_TASKS: usize = 16;

fn valid_guest_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.contains(['\\', '\0'])
        && path[1..]
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
}

struct TaskHost {
    loader: Arc<Loader>,
    filesystem: WasiFilesystemCtx,
    slots: Arc<Semaphore>,
}

/// Register tasks on the parent's linker and keep their state in its WASI table.
/// Call this once for the store whose preopens should be inherited.
pub fn add_to_linker<T: WasiView + 'static>(linker: &mut Linker<T>, parent: &mut T) -> Result<()> {
    let view = parent.ctx();
    let filesystem = view.ctx.filesystem();
    let host = TaskHost {
        loader: Arc::new(Loader::new(filesystem)?),
        filesystem: filesystem.clone(),
        slots: Arc::new(Semaphore::new(MAX_TASKS)),
    };
    view.table.push(host)?;
    tasks::add_to_linker::<T, HasSelf<ResourceTable>>(linker, |state| state.ctx().table)
}

pub struct Task {
    _slot: OwnedSemaphorePermit,
    abort: AbortHandle,
    status: watch::Receiver<Option<ExitStatus>>,
}

impl Task {
    fn launch(
        slot: OwnedSemaphorePermit,
        command: impl Future<Output = Result<u32>> + Send + 'static,
    ) -> Self {
        let (send, status) = watch::channel(None);
        let running = tokio::spawn(command);
        let abort = running.abort_handle();
        tokio::spawn(async move {
            let status = match running.await {
                Ok(Ok(code)) => ExitStatus::Exited(code),
                Err(error) if error.is_cancelled() => ExitStatus::Cancelled,
                Ok(Err(error)) => {
                    eprintln!("WASI task failed: {error:#}");
                    ExitStatus::Failed
                }
                Err(error) => {
                    eprintln!("WASI task runner failed: {error:#}");
                    ExitStatus::Failed
                }
            };
            let _ = send.send(Some(status));
        });
        Self {
            _slot: slot,
            abort,
            status,
        }
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

impl tasks::Host for ResourceTable {}

impl tasks::HostTask for ResourceTable {
    fn cancel(&mut self, handle: Resource<Task>) -> Result<()> {
        self.get(&handle)?.abort.abort();
        Ok(())
    }

    fn drop(&mut self, handle: Resource<Task>) -> Result<()> {
        drop(self.delete(handle)?);
        Ok(())
    }
}

impl<T> tasks::HostTaskWithStore<T> for HasSelf<ResourceTable> {
    async fn wait(store: &Accessor<T, Self>, handle: Resource<Task>) -> Result<ExitStatus> {
        let mut status = store.with(|mut access| {
            Ok::<_, wasmtime::Error>(access.get().get(&handle)?.status.clone())
        })?;
        Ok(status.wait_for(Option::is_some).await?.unwrap())
    }
}

impl<T> tasks::HostWithStore<T> for HasSelf<ResourceTable> {
    async fn spawn(
        accessor: &Accessor<T, Self>,
        path: String,
        args: Vec<String>,
        mut stdin: Option<StreamReader<u8>>,
    ) -> Result<Result<Spawned, SpawnError>> {
        let request = accessor.with(|mut store| {
            if !valid_guest_path(&path) {
                return Err(SpawnError::InvalidPath);
            }
            let host = store
                .get()
                .iter_mut()
                .find_map(|entry| entry.downcast_ref::<TaskHost>())
                .ok_or(SpawnError::PermissionDenied)?;
            let slot = host
                .slots
                .clone()
                .try_acquire_owned()
                .map_err(|_| SpawnError::LimitReached)?;
            Ok((host.loader.clone(), host.filesystem.clone(), slot))
        });
        let prepared = match request {
            Ok((loader, filesystem, slot)) => {
                tokio::task::spawn_blocking(move || {
                    let executable = loader.prepare(&path)?;
                    Ok((executable, path, filesystem, slot))
                })
                .await?
            }
            Err(error) => Err(error),
        };
        accessor.with(|mut store| {
            let (executable, path, filesystem, slot) = match prepared {
                Ok(command) => command,
                Err(error) => {
                    if let Some(input) = &mut stdin {
                        input.close(&mut store)?;
                    }
                    return Ok(Err(error));
                }
            };
            let mut wasi = WasiCtx::builder();
            wasi.arg(&path).args(&args);
            if let Some(input) = stdin {
                let (to_child, reader) = tokio::io::duplex(CHUNK);
                input.pipe(&mut store, Input(to_child))?;
                wasi.stdin(AsyncStdinStream::new(reader));
            }

            let (out, stdout) = tokio::io::duplex(CHUNK);
            let (err, stderr) = tokio::io::duplex(CHUNK);
            let stdout = StreamReader::new(&mut store, Output(stdout))?;
            let stderr = StreamReader::new(&mut store, Output(stderr))?;
            let out = AsyncStdoutStream::new(CHUNK, out);
            let err = AsyncStdoutStream::new(CHUNK, err);
            let flush_out = out.p2_stream();
            let flush_err = err.p2_stream();
            wasi.stdout(out).stderr(err);

            let mut wasi = wasi.build();
            *wasi.filesystem() = filesystem;
            let child = Task::launch(slot, async move {
                let code = run_command(&executable, wasi).await;
                // The P2 output adapters buffer writes. Flush before closing the streams.
                let (output, errors) =
                    tokio::join!(flush_output(flush_out), flush_output(flush_err));
                code.map(|code| {
                    if output.is_err() || errors.is_err() {
                        code.max(1)
                    } else {
                        code
                    }
                })
            });
            let child = store.get().push(child)?;
            Ok(Ok(Spawned {
                child,
                stdout,
                stderr,
            }))
        })
    }
}

async fn flush_output(mut stream: Box<dyn OutputStream>) -> Result<(), StreamError> {
    stream.flush()?;
    stream.ready().await;
    stream.check_write()?;
    Ok(())
}

struct Input(DuplexStream);

impl<T> StreamConsumer<T> for Input {
    type Item = u8;

    fn poll_consume(
        mut self: Pin<&mut Self>,
        cx: &mut PollContext<'_>,
        store: StoreContextMut<T>,
        src: Source<u8>,
        finish: bool,
    ) -> Poll<Result<StreamResult>> {
        let mut src = src.as_direct(store);
        let bytes = src.remaining();
        if bytes.is_empty() {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        match Pin::new(&mut self.0).poll_write(cx, bytes) {
            Poll::Ready(Ok(n)) if n > 0 => {
                src.mark_read(n);
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(_) => Poll::Ready(Ok(StreamResult::Dropped)),
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

struct Output(DuplexStream);

impl<T> StreamProducer<T> for Output {
    type Item = u8;
    type Buffer = BytesMut;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut PollContext<'_>,
        mut store: StoreContextMut<'a, T>,
        dst: Destination<'a, u8, BytesMut>,
        finish: bool,
    ) -> Poll<Result<StreamResult>> {
        if dst.remaining(store.as_context_mut()) == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let mut dst = dst.as_direct(store, CHUNK);
        let mut bytes = ReadBuf::new(dst.remaining());
        match Pin::new(&mut self.0).poll_read(cx, &mut bytes) {
            Poll::Ready(Ok(())) if bytes.filled().is_empty() => {
                Poll::Ready(Ok(StreamResult::Dropped))
            }
            Poll::Ready(Ok(())) => {
                let count = bytes.filled().len();
                dst.mark_written(count);
                Poll::Ready(Ok(StreamResult::Completed))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error.into())),
            Poll::Pending if finish => Poll::Ready(Ok(StreamResult::Cancelled)),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::pending, time::Duration};
    use tokio::{sync::oneshot, time::timeout};

    #[tokio::test]
    async fn wait_can_be_repeated_after_cancel() {
        let slot = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
        let task = Task::launch(slot, pending());
        task.abort.abort();
        let mut status = task.status.clone();
        for _ in 0..2 {
            let exit = timeout(Duration::from_secs(1), status.wait_for(Option::is_some))
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(*exit, Some(ExitStatus::Cancelled)));
        }
    }

    #[tokio::test]
    async fn dropping_a_task_cancels_its_command() {
        let (send, closed) = oneshot::channel::<()>();
        let slot = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
        let task = Task::launch(slot, async move {
            let _send = send;
            pending().await
        });
        drop(task);
        assert!(
            timeout(Duration::from_secs(1), closed)
                .await
                .unwrap()
                .is_err()
        );
    }
}
