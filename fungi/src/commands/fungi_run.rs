use wasmtime_cli::commands::{CliLinker, RunCommand};

#[derive(clap::Args)]
pub struct RunArgs {
    /// Allow this component to spawn WASI commands from its --dir mounts.
    /// Children inherit access to all of those directories (experimental).
    #[arg(long)]
    pub tasks: bool,

    #[command(flatten)]
    pub command: RunCommand,
}

/// Use Wasmtime's normal CLI setup, adding the task imports before instantiation.
pub async fn run_with_tasks(mut command: RunCommand) -> wasmtime::Result<()> {
    command.run.common.init_logging()?;
    wasmtime::ensure!(
        command.run.validate_cli_enabled()? != Some(false)
            && command.run.common.wasi.p3 != Some(false),
        "--tasks requires WASI CLI and WASIp3"
    );
    wasmtime::ensure!(
        command.run.common.debug.debugger.is_none(),
        "--tasks does not support a debugger sidecar"
    );
    command
        .run
        .common
        .wasm
        .component_model_async
        .get_or_insert(true);
    let engine = command.new_engine()?;
    let main = command.run.load_module(
        &engine,
        command.module_and_args[0].as_ref(),
        command.module_bytes,
    )?;
    let (mut store, mut linker) = command.new_store_and_linker(&engine, &main)?;
    let CliLinker::Component(components) = &mut linker else {
        wasmtime::bail!("--tasks requires a WebAssembly component");
    };
    fungi_runtime::tasks::add_to_linker(components, store.data_mut())?;
    command
        .instantiate_and_run(&engine, &mut linker, &main, &mut store)
        .await?;
    Ok(())
}
