use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use cap_primitives::fs;
use wasmtime::{
    Config, Engine, Result,
    component::{Component, Linker, ResourceTable},
};
use wasmtime_wasi::{
    filesystem::{Descriptor, WasiFilesystemCtx, WasiFilesystemCtxView},
    p2::bindings::CommandPre,
    p3::bindings::filesystem::preopens,
};

use super::{SpawnError, command::Context};

const MAX_COMPONENT_BYTES: u64 = 64 * 1024 * 1024;

pub(super) struct Loader {
    directories: Vec<(PathBuf, Arc<File>)>,
    linker: Linker<Context>,
}

impl Loader {
    pub fn new(filesystem: &mut WasiFilesystemCtx) -> Result<Self> {
        // Use WASI's preopen descriptors, even if the original host paths change.
        // A temporary table keeps these lookups out of the parent's resource table.
        let mut table = ResourceTable::new();
        let mut view = WasiFilesystemCtxView {
            ctx: filesystem,
            table: &mut table,
        };
        let mut directories = Vec::new();
        for (fd, name) in preopens::Host::get_directories(&mut view)? {
            let Descriptor::Dir(dir) = view.table.delete(fd)? else {
                wasmtime::bail!("expected a directory preopen");
            };
            let name = name.trim_start_matches("./").trim_matches('/');
            let prefix = PathBuf::from(format!("/{name}"));
            wasmtime::ensure!(
                !directories.iter().any(|(other, _)| other == &prefix),
                "ambiguous WASI preopen for --tasks: {}",
                prefix.display()
            );
            directories.push((prefix, dir.dir));
        }
        directories.sort_by_key(|(prefix, _)| std::cmp::Reverse(prefix.components().count()));
        // Children share a fuel-metered engine independent of the parent CLI flags.
        let engine = Engine::new(Config::new().consume_fuel(true))?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_async(&mut linker)?;
        Ok(Self {
            directories,
            linker,
        })
    }

    fn open(&self, path: &str) -> Result<File, SpawnError> {
        let path = Path::new(path);
        let (dir, relative) = self
            .directories
            .iter()
            .find_map(|(prefix, dir)| path.strip_prefix(prefix).ok().map(|name| (dir, name)))
            .ok_or(SpawnError::PermissionDenied)?;
        if relative.as_os_str().is_empty() {
            return Err(SpawnError::InvalidExecutable);
        }
        if !fs::stat(dir, relative, fs::FollowSymlinks::Yes)
            .map_err(file_error)?
            .is_file()
        {
            return Err(SpawnError::InvalidExecutable);
        }
        let file =
            fs::open(dir, relative, fs::OpenOptions::new().read(true)).map_err(file_error)?;
        if !file.metadata().map_err(file_error)?.is_file() {
            return Err(SpawnError::InvalidExecutable);
        }
        Ok(file)
    }

    pub fn prepare(&self, path: &str) -> Result<CommandPre<Context>, SpawnError> {
        let mut bytes = Vec::new();
        self.open(path)?
            .take(MAX_COMPONENT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(file_error)?;
        if bytes.len() as u64 > MAX_COMPONENT_BYTES {
            return Err(SpawnError::InvalidExecutable);
        }
        let component = Component::from_binary(self.linker.engine(), &bytes)
            .map_err(|_| SpawnError::InvalidExecutable)?;
        self.linker
            .instantiate_pre(&component)
            .and_then(CommandPre::new)
            .map_err(|_| SpawnError::InvalidExecutable)
    }
}

fn file_error(error: std::io::Error) -> SpawnError {
    match error.kind() {
        ErrorKind::NotFound => SpawnError::NotFound,
        ErrorKind::PermissionDenied => SpawnError::PermissionDenied,
        _ => SpawnError::InvalidExecutable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmtime_wasi::{FsPerms, WasiCtx};

    #[test]
    fn loader_uses_the_most_specific_wasi_preopen() -> Result<()> {
        let mut wasi = WasiCtx::builder();
        wasi.preopened_dir("src", "/", FsPerms::ReadOnly)?;
        wasi.preopened_dir(".", "demo", FsPerms::ReadOnly)?;
        let loader = Loader::new(wasi.build().filesystem())?;
        assert!(loader.open("/lib.rs").is_ok());
        assert!(loader.open("/demo/Cargo.toml").is_ok());
        assert!(matches!(
            loader.open("/demo/lib.rs"),
            Err(SpawnError::NotFound)
        ));
        assert!(matches!(
            loader.open("/demo-other/Cargo.toml"),
            Err(SpawnError::NotFound)
        ));
        Ok(())
    }

    #[test]
    fn duplicate_guest_paths_are_ambiguous() -> Result<()> {
        let mut wasi = WasiCtx::builder();
        wasi.preopened_dir(".", "/demo", FsPerms::ReadOnly)?;
        wasi.preopened_dir("src", "demo/", FsPerms::ReadOnly)?;
        assert!(Loader::new(wasi.build().filesystem()).is_err());
        Ok(())
    }
}
