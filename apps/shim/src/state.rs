//! Task lifecycle bookkeeping shared by the task service and the exit
//! watcher.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::SystemTime;

#[cfg(any(feature = "vm", test))]
mod starts {
    use pvisor_guest::api::{ExecLaunch, GuestFrameWrite, Request};
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub(crate) struct VmStarts(Arc<Mutex<HashSet<String>>>);

    pub(crate) struct VmStart {
        owner: Arc<Mutex<HashSet<String>>>,
        id: String,
        dispatched: bool,
    }

    impl VmStarts {
        pub(crate) fn reserve(&self, id: &str) -> Option<VmStart> {
            self.0
                .lock()
                .expect("VM starts")
                .insert(id.to_owned())
                .then(|| VmStart {
                    owner: self.0.clone(),
                    id: id.to_owned(),
                    dispatched: false,
                })
        }

        pub(crate) fn owns(&self, start: &VmStart) -> bool {
            Arc::ptr_eq(&self.0, &start.owner)
        }
    }

    impl VmStart {
        pub(crate) fn dispatch(
            &mut self,
            writer: &mut impl GuestFrameWrite,
            launch: ExecLaunch,
        ) -> std::io::Result<()> {
            self.dispatched = true;
            writer.write_frame(&Request::Start { launch })
        }

        pub(crate) fn resolved(&mut self) {
            self.dispatched = false;
        }
    }

    impl Drop for VmStart {
        fn drop(&mut self) {
            // A lost Start reply leaves the ID reserved until task teardown.
            if !self.dispatched {
                self.owner.lock().expect("VM starts").remove(&self.id);
            }
        }
    }
}
#[cfg(any(feature = "vm", test))]
pub(crate) use starts::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskStatus {
    Created,
    Running,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExitInfo {
    pub(crate) status: u32,
    pub(crate) exited_at: SystemTime,
}

/// Which process inside a task an exit belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExitTarget {
    Init,
    Exec(String),
}

/// One `exec`-added process of a task.
#[derive(Clone, Debug)]
pub(crate) struct ExecEntry {
    pub(crate) exec_id: String,
    pub(crate) stdin: Option<String>,
    pub(crate) stdout: Option<String>,
    pub(crate) stderr: Option<String>,
    pub(crate) terminal: bool,
    pub(crate) pid: Option<u32>,
    pub(crate) status: TaskStatus,
    pub(crate) exit: Option<ExitInfo>,
}

impl ExecEntry {
    pub(crate) fn new(
        exec_id: &str,
        stdin: Option<String>,
        stdout: Option<String>,
        stderr: Option<String>,
        terminal: bool,
        pid: Option<u32>,
    ) -> Self {
        ExecEntry {
            exec_id: exec_id.to_string(),
            stdin,
            stdout,
            stderr,
            terminal,
            pid,
            status: TaskStatus::Created,
            exit: None,
        }
    }

    /// Transition Created -> Running.
    pub(crate) fn mark_started(&mut self, pid: u32) -> bool {
        if self.status != TaskStatus::Created {
            return false;
        }
        self.status = TaskStatus::Running;
        self.pid = Some(pid);
        true
    }

    /// Record the process exit; repeated notifications are no-ops.
    pub(crate) fn mark_exited(&mut self, status: u32, exited_at: SystemTime) -> bool {
        if self.status == TaskStatus::Stopped {
            return false;
        }
        self.status = TaskStatus::Stopped;
        self.exit = Some(ExitInfo { status, exited_at });
        true
    }
}

/// One tracked task (container init process plus its exec processes).
#[derive(Clone, Debug)]
pub(crate) struct TaskEntry {
    pub(crate) id: String,
    pub(crate) bundle: PathBuf,
    pub(crate) stdin: Option<String>,
    pub(crate) stdout: Option<String>,
    pub(crate) stderr: Option<String>,
    pub(crate) terminal: bool,
    pub(crate) pid: Option<u32>,
    pub(crate) status: TaskStatus,
    pub(crate) exit: Option<ExitInfo>,
    pub(crate) execs: HashMap<String, ExecEntry>,
    /// VM tasks: bridged injection ports whose `/run/pvisor-bridge-*`
    /// sockets must be unlinked when the task goes away.
    pub(crate) bridge_ports: Vec<u16>,
}

impl TaskEntry {
    pub(crate) fn new(
        id: &str,
        bundle: PathBuf,
        stdin: Option<String>,
        stdout: Option<String>,
        stderr: Option<String>,
        terminal: bool,
        pid: Option<u32>,
    ) -> Self {
        TaskEntry {
            id: id.to_string(),
            bundle,
            stdin,
            stdout,
            stderr,
            terminal,
            pid,
            status: TaskStatus::Created,
            exit: None,
            execs: HashMap::new(),
            bridge_ports: Vec::new(),
        }
    }

    /// Transition Created -> Running. Returns whether the transition applied.
    pub(crate) fn mark_started(&mut self, pid: u32) -> bool {
        if self.status != TaskStatus::Created {
            return false;
        }
        self.status = TaskStatus::Running;
        self.pid = Some(pid);
        true
    }

    /// Record the init process exit. Transitions from Created (killed
    /// before start) and Running are both legal; repeats are no-ops.
    pub(crate) fn mark_exited(&mut self, status: u32, exited_at: SystemTime) -> bool {
        if self.status == TaskStatus::Stopped {
            return false;
        }
        self.status = TaskStatus::Stopped;
        self.exit = Some(ExitInfo { status, exited_at });
        true
    }

    /// True once the task may be deleted per the task v2 protocol.
    pub(crate) fn can_delete(&self) -> bool {
        self.status == TaskStatus::Stopped
    }

    /// Register an exec process; false when the exec id already exists.
    pub(crate) fn add_exec(&mut self, exec: ExecEntry) -> bool {
        if self.execs.contains_key(&exec.exec_id) {
            return false;
        }
        self.execs.insert(exec.exec_id.clone(), exec);
        true
    }

    /// VM execs report exits through their guest control connection.
    #[cfg(feature = "vm")]
    pub(crate) fn record_guest_exit(&mut self, exec_id: &str, exit: ExitInfo) -> bool {
        self.execs
            .get_mut(exec_id)
            .is_some_and(|exec| exec.mark_exited(exit.status, exit.exited_at))
    }

    /// Attribute a host waitpid result to its init, runner or exec.
    pub(crate) fn record_host_exit(
        &mut self,
        pid: u32,
        exit: ExitInfo,
        vm: bool,
    ) -> Option<ExitTarget> {
        if self.pid == Some(pid) && self.mark_exited(exit.status, exit.exited_at) {
            return Some(ExitTarget::Init);
        }
        // VM init is the host runner; its execs belong to the guest PID namespace.
        if vm {
            return None;
        }
        for (exec_id, exec) in self.execs.iter_mut() {
            if exec.pid == Some(pid) && exec.mark_exited(exit.status, exit.exited_at) {
                return Some(ExitTarget::Exec(exec_id.clone()));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> TaskEntry {
        TaskEntry::new(
            "c1",
            PathBuf::from("/bundle"),
            None,
            None,
            None,
            false,
            None,
        )
    }

    #[test]
    fn created_entry_waits_for_start() {
        let mut task = entry();
        assert_eq!(task.status, TaskStatus::Created);
        assert!(!task.can_delete());
        assert!(task.mark_started(42));
        assert_eq!(task.status, TaskStatus::Running);
        assert_eq!(task.pid, Some(42));
    }

    #[test]
    fn start_is_idempotent_and_one_way() {
        let mut task = entry();
        assert!(task.mark_started(42));
        assert!(!task.mark_started(43));
        assert_eq!(task.pid, Some(42));
    }

    #[test]
    fn exit_from_running_and_created_are_legal() {
        let mut running = entry();
        running.mark_started(7);
        let at = SystemTime::now();
        assert!(running.mark_exited(3, at));
        assert_eq!(running.exit.map(|e| e.status), Some(3));
        assert!(!running.mark_exited(9, at), "second exit is a no-op");

        let mut created = entry();
        assert!(created.mark_exited(137, at));
        assert!(created.can_delete());
    }

    #[test]
    fn delete_requires_stopped() {
        let mut task = entry();
        assert!(!task.can_delete());
        task.mark_started(7);
        assert!(!task.can_delete());
        task.mark_exited(0, SystemTime::now());
        assert!(task.can_delete());
    }

    fn task_with_execs() -> TaskEntry {
        let mut task = entry();
        task.mark_started(10);
        assert!(task.add_exec(ExecEntry::new("e1", None, None, None, false, Some(11),)));
        task
    }

    fn launch() -> pvisor_guest::api::ExecLaunch {
        serde_json::from_value(serde_json::json!({"argv":["true"]})).unwrap()
    }

    #[test]
    fn vm_start_reservation_fences_duplicate_and_uncertain_dispatch() {
        let starts = VmStarts::default();
        let other = VmStarts::default();
        let first = starts.reserve("exec").unwrap();
        assert!(starts.owns(&first));
        assert!(!other.owns(&first));
        assert!(starts.reserve("exec").is_none());
        assert!(starts.reserve("independent").is_some());
        drop(first);
        let mut retry = starts.reserve("exec").unwrap();
        retry.dispatch(&mut Vec::new(), launch()).unwrap();
        retry.resolved();
        drop(retry);
        let mut lost = starts.reserve("exec").unwrap();
        lost.dispatch(&mut Vec::new(), launch()).unwrap();
        drop(lost);
        assert!(starts.reserve("exec").is_none());
        assert!(other.reserve("exec").is_some());
    }

    #[test]
    fn concurrent_vm_requests_dispatch_once() {
        use pvisor_guest::api::{GuestFrameRead, Request};

        let starts = VmStarts::default();
        let gate = std::sync::Barrier::new(2);
        let guest = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            let attempt = || {
                let slot = starts.reserve("same");
                gate.wait();
                if let Some(mut start) = slot {
                    start
                        .dispatch(&mut *guest.lock().unwrap(), launch())
                        .unwrap();
                }
            };
            scope.spawn(attempt);
            scope.spawn(attempt);
        });
        let bytes = guest.into_inner().unwrap();
        let mut wire = bytes.as_slice();
        assert!(matches!(
            wire.read_frame::<Request>().unwrap(),
            Request::Start { .. }
        ));
        assert!(wire.is_empty());
        assert!(starts.reserve("same").is_none());
    }

    #[test]
    fn exec_ids_cannot_collide() {
        let mut task = task_with_execs();
        assert!(!task.add_exec(ExecEntry::new("e1", None, None, None, false, Some(12),)));
        assert_eq!(task.execs.len(), 1);
        assert!(task.add_exec(ExecEntry::new("e2", None, None, None, false, Some(13),)));
    }

    #[test]
    fn exec_lifecycle_transitions() {
        let mut task = task_with_execs();
        let exec = task.execs.get_mut("e1").expect("exec exists");
        assert!(exec.mark_started(11));
        assert!(!exec.mark_started(99));
        let at = SystemTime::now();
        assert!(exec.mark_exited(4, at));
        assert!(!exec.mark_exited(4, at));
        assert_eq!(exec.exit.map(|e| e.status), Some(4));
    }

    #[test]
    fn exits_are_attributed_by_pid() {
        let mut task = task_with_execs();
        task.execs.get_mut("e1").expect("exec").mark_started(11);
        let at = SystemTime::now();
        let exit = ExitInfo {
            status: 5,
            exited_at: at,
        };

        assert_eq!(
            task.record_host_exit(11, exit, false),
            Some(ExitTarget::Exec("e1".to_string()))
        );
        // Repeated notification for the same pid is a no-op.
        assert_eq!(task.record_host_exit(11, exit, false), None);
        assert_eq!(
            task.record_host_exit(
                10,
                ExitInfo {
                    status: 0,
                    exited_at: at
                },
                false
            ),
            Some(ExitTarget::Init)
        );
        // Unknown pids are ignored.
        assert_eq!(task.record_host_exit(404, exit, false), None);
    }

    #[cfg(feature = "vm")]
    #[test]
    fn host_exit_never_completes_a_same_numbered_guest_exec() {
        for vm_first in [true, false] {
            let mut guest = task_with_execs();
            guest.execs.get_mut("e1").unwrap().mark_started(11);
            let mut host = entry();
            host.mark_started(11);
            let exit = ExitInfo {
                status: 3,
                exited_at: SystemTime::now(),
            };
            let mut tasks = [(&mut guest, true), (&mut host, false)];
            if !vm_first {
                tasks.reverse();
            }
            assert_eq!(
                tasks
                    .into_iter()
                    .find_map(|(task, vm)| task.record_host_exit(11, exit, vm)),
                Some(ExitTarget::Init)
            );
            assert_eq!(host.exit, Some(exit));
            assert_eq!(guest.execs["e1"].status, TaskStatus::Running);
            assert_eq!(guest.record_host_exit(11, exit, true), None);
            assert!(guest.record_guest_exit("e1", ExitInfo { status: 7, ..exit }));
            assert!(!guest.record_guest_exit("e1", ExitInfo { status: 8, ..exit }));
            assert_eq!(guest.execs["e1"].exit.unwrap().status, 7);
            assert_eq!(
                guest.record_host_exit(10, exit, true),
                Some(ExitTarget::Init)
            );
        }
    }

    #[test]
    fn init_pid_wins_when_pids_collide() {
        // Pids are unique per process, so this cannot happen in practice;
        // the mapping still stays deterministic.
        let mut task = task_with_execs();
        let init_pid = task.pid.unwrap_or(0);
        task.execs.get_mut("e1").expect("exec").pid = Some(init_pid);
        let at = SystemTime::now();
        assert_eq!(
            task.record_host_exit(
                init_pid,
                ExitInfo {
                    status: 2,
                    exited_at: at
                },
                false
            ),
            Some(ExitTarget::Init)
        );
    }
}
