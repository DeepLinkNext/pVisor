use crate::vmm::Vmm;
use std::sync::{Arc, Mutex, Weak};

/// Weak live control reference; transitions are serialized internally.
#[derive(Clone)]
pub struct VmmHandle {
    pub(crate) vmm: Weak<Mutex<Vmm>>,
    pub(crate) transition: Arc<Mutex<()>>,
    #[cfg(unix)]
    pub(crate) idle: Arc<crate::guest_idle::IdleGate>,
    #[cfg(unix)]
    pub(crate) cold_pager_started: Arc<std::sync::atomic::AtomicBool>,
}

/// Access available only within a quiescence callback; cannot escape its lifetime.
/// Windows rejects quiescence requests without invoking the callback.
pub struct FrozenMachine<'a> {
    #[cfg(unix)]
    pub(crate) inner: &'a mut Vmm,
    #[cfg(windows)]
    _borrow: std::marker::PhantomData<&'a mut Vmm>,
}
