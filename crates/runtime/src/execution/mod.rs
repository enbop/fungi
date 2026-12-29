//! In-process execution of WASI commands. Callers supply the authorized bytes
//! and WASI context, and own the lifetime of each execution.

mod command;
mod handle;

pub(crate) use command::{Command, CommandEngine};
pub(crate) use handle::{Handle, Outcome};
