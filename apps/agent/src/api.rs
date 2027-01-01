//! Process entry for `pvisor agent`. The parser and provider adapters are private.
//!
//! ```
//! use pvisor_agent::api::{Application, CommandLine};
//! let entry: fn() -> anyhow::Result<i32> = Application::run;
//! ```
//! ```compile_fail
//! use pvisor_agent::native::launch;
//! ```

/// Stateless owner of the installed agent command.
pub struct Application;

/// Entry contract for the agent process, not an embedding API.
pub trait CommandLine {
    /// Call once before starting threads. Parses process arguments and uses inherited
    /// streams. Help and invalid arguments exit before launching a provider. Native
    /// launch may build an image and replace this process with a writable VM run.
    /// Delegation returns the adapter's exit code and can leave pending changes.
    /// Errors do not undo completed effects. Non-Unix platforms return Unsupported.
    fn run() -> anyhow::Result<i32>;
}
