use crate::api::{Shim, ShimRuntime};

impl ShimRuntime for Shim {
    fn run() -> anyhow::Result<()> {
        #[cfg(target_os = "linux")]
        {
            if crate::child::run_internal_if_requested()? {
                return Ok(());
            }
            // containerd spawns one shim per pod; avoid one host-sized worker
            // pool per shim on many-core nodes. One-shot containerd actions
            // only run a single bootstrap path and use a current-thread runtime.
            let args: Vec<_> = std::env::args_os().collect();
            let one_shot = containerd_shim::parse(&args[1..]).is_ok_and(|flags| {
                flags.info || flags.version || matches!(flags.action.as_str(), "start" | "delete")
            });
            let runtime = if one_shot {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
            } else {
                const MAX_WORKER_THREADS: usize = 4;
                const MAX_BLOCKING_THREADS: usize = 64;
                let worker_threads = std::thread::available_parallelism()
                    .map(usize::from)
                    .unwrap_or(1)
                    .clamp(1, MAX_WORKER_THREADS);
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(worker_threads)
                    .max_blocking_threads(MAX_BLOCKING_THREADS)
                    .enable_all()
                    .build()?
            };
            runtime.block_on(crate::service::bootstrap())?;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "containerd-shim-pvisor-v2 only supports Linux hosts",
            )
            .into())
        }
    }
}
