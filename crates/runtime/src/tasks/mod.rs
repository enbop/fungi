use std::{
    pin::Pin,
    sync::Arc,
    task::{Context as PollContext, Poll},
};

use bytes::BytesMut;
use tokio::{
    io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf},
    sync::{OwnedSemaphorePermit, Semaphore},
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

mod loader;
use crate::execution::{Handle, Outcome};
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
    handle: Handle,
    // Completed tasks still occupy a slot until the guest drops the resource.
    _slot: OwnedSemaphorePermit,
}

impl Drop for Task {
    fn drop(&mut self) {
        // Preserve the public Task: Drop bound. Dropping the handle requests cancellation.
    }
}

impl tasks::Host for ResourceTable {}

impl tasks::HostTask for ResourceTable {
    fn cancel(&mut self, handle: Resource<Task>) -> Result<()> {
        self.get(&handle)?.handle.cancel();
        Ok(())
    }

    fn drop(&mut self, handle: Resource<Task>) -> Result<()> {
        drop(self.delete(handle)?);
        Ok(())
    }
}

impl<T> tasks::HostTaskWithStore<T> for HasSelf<ResourceTable> {
    async fn wait(store: &Accessor<T, Self>, handle: Resource<Task>) -> Result<ExitStatus> {
        let wait =
            store.with(|mut access| access.get().get(&handle).map(|task| task.handle.wait()))?;
        Ok(match wait.await? {
            Outcome::Exited(code) => ExitStatus::Exited(code),
            Outcome::Cancelled => ExitStatus::Cancelled,
            Outcome::Failed => ExitStatus::Failed,
        })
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
            let handle = Handle::launch(async move {
                let code = executable.run(wasi).await;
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
            let child = store.get().push(Task {
                handle,
                _slot: slot,
            })?;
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

    #[test]
    fn task_implements_drop() {
        #[allow(drop_bounds)]
        fn requires_drop<T: Drop>() {}
        requires_drop::<Task>();
    }

    #[tokio::test]
    async fn completed_task_holds_its_slot_until_drop() -> Result<()> {
        let slots = Arc::new(Semaphore::new(1));
        let task = Task {
            handle: Handle::launch(async { Ok(0) }),
            _slot: slots.clone().try_acquire_owned()?,
        };
        assert_eq!(task.handle.wait().await?, Outcome::Exited(0));
        assert_eq!(slots.available_permits(), 0);
        drop(task);
        assert_eq!(slots.available_permits(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn dropping_a_task_cancels_its_command_with_a_waiter() -> Result<()> {
        let (started, ready) = oneshot::channel();
        let slots = Arc::new(Semaphore::new(1));
        let task = Task {
            handle: Handle::launch(async move {
                started.send(()).unwrap();
                pending().await
            }),
            _slot: slots.clone().try_acquire_owned()?,
        };
        ready.await?;
        let waiting = task.handle.wait();
        drop(task);
        assert_eq!(slots.available_permits(), 1);
        assert_eq!(
            timeout(Duration::from_secs(1), waiting).await??,
            Outcome::Cancelled
        );
        Ok(())
    }
}
