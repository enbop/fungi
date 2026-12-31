use wasmtime::{
    Config, Engine, Result, Store, StoreLimits, StoreLimitsBuilder,
    component::{Component, Linker, ResourceTable},
};
use wasmtime_wasi::{I32Exit, WasiCtx, WasiCtxView, WasiView, p2::bindings::CommandPre};

const FUEL: u64 = 200_000_000;
const MEMORY: usize = 64 * 1024 * 1024;

/// Shared by the commands of a single parent, independent of its CLI flags.
pub(crate) struct CommandEngine {
    linker: Linker<Context>,
}

impl CommandEngine {
    pub(crate) fn new() -> Result<Self> {
        let engine = Engine::new(Config::new().consume_fuel(true))?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)?;
        Ok(Self { linker })
    }

    pub(crate) fn prepare(&self, bytes: &[u8]) -> Result<Command> {
        let component = Component::from_binary(self.linker.engine(), bytes)?;
        let pre = self.linker.instantiate_pre(&component)?;
        Ok(Command(CommandPre::new(pre)?))
    }
}

pub(crate) struct Command(CommandPre<Context>);

impl Command {
    pub(crate) async fn run(self, wasi: WasiCtx) -> Result<u32> {
        let mut store = Store::new(self.0.engine(), Context::new(wasi));
        store.limiter(|cx| &mut cx.limits);
        store.set_fuel(FUEL)?;
        store.fuel_async_yield_interval(Some(100_000))?;
        let cmd = self.0.instantiate_async(&mut store).await?;
        match cmd.wasi_cli_run().call_run(&mut store).await {
            Ok(Ok(())) => Ok(0),
            Ok(Err(())) => Ok(1),
            Err(error) => Ok(error.downcast::<I32Exit>()?.0.try_into()?),
        }
    }
}

struct Context {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
}

impl Context {
    fn new(wasi: WasiCtx) -> Self {
        Self {
            wasi,
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new().memory_size(MEMORY).build(),
        }
    }
}

impl WasiView for Context {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}
