use wasmtime::{Result, Store, StoreLimitsBuilder, component::ResourceTable};
use wasmtime_wasi::{I32Exit, WasiCtx, WasiCtxView, WasiView, p2::bindings::CommandPre};

pub const FUEL: u64 = 200_000_000;
const MEMORY: usize = 64 * 1024 * 1024;

pub struct Context {
    wasi: WasiCtx,
    table: ResourceTable,
    pub limits: wasmtime::StoreLimits,
}

impl Context {
    pub fn new(wasi: WasiCtx) -> Self {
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

pub async fn run_command(pre: &CommandPre<Context>, wasi: WasiCtx) -> Result<u32> {
    let mut store = Store::new(pre.engine(), Context::new(wasi));
    store.limiter(|cx| &mut cx.limits);
    store.set_fuel(FUEL)?;
    store.fuel_async_yield_interval(Some(100_000))?;
    let cmd = pre.instantiate_async(&mut store).await?;
    match cmd.wasi_cli_run().call_run(&mut store).await {
        Ok(Ok(())) => Ok(0),
        Ok(Err(())) => Ok(1),
        Err(error) if error.is::<I32Exit>() => {
            Ok(error.downcast_ref::<I32Exit>().unwrap().0.try_into()?)
        }
        Err(error) => Err(error),
    }
}
