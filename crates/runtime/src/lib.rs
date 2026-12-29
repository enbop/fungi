//! Host implementations of Fungi runtime interfaces for WASI components.

mod execution;

/// Start and manage WASI child tasks through `fungi:runtime/tasks`.
pub mod tasks;
