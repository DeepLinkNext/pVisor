// SPDX-License-Identifier: MPL-2.0

use alloc::{
    boxed::Box,
    collections::BTreeMap,
    sync::{Arc, Weak},
};
use core::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

use ostd::sync::{LocalIrqDisabled, SpinLock, SpinLockGuard};

use super::Clock;

/// A timeout, represented in one of the two ways.
#[derive(Clone, Debug)]
pub(crate) enum Timeout {
    /// The timeout is reached _after_ the `Duration` time is elapsed.
    After(Duration),
    /// The timeout is reached _when_ the clock's time is equal to `Duration`.
    When(Duration),
}

/// A timer with periodic functionality.
///
/// Setting the timer will trigger a callback function upon expiration of
/// the set time. To enable its periodic functionality, users should set
/// its `interval` field with [`TimerGuard::set_interval`]. By doing this,
/// the timer will use the interval time to configure a new timing after expiration.
pub(crate) struct Timer {
    inner: SpinLock<TimerInner>,
    timer_manager: Arc<TimerManager>,
    registered_callback: Box<dyn Fn(TimerGuard) + Send + Sync>,
}

#[derive(Default)]
struct TimerInner {
    interval: Duration,
    timer_callback: Weak<TimerCallback>,
}

/// A guard that provides exclusive access to a `Timer`.
pub(crate) struct TimerGuard<'a> {
    inner: SpinLockGuard<'a, TimerInner, LocalIrqDisabled>,
    timer: &'a Arc<Timer>,
}

impl TimerGuard<'_> {
    /// Sets the interval time for this timer.
    ///
    /// The timer will be reset with the interval time upon expiration.
    pub(crate) fn set_interval(&mut self, interval: Duration) {
        self.inner.interval = interval;
    }

    /// Sets the timer with a timeout.
    ///
    /// The registered callback function of this timer will be invoked
    /// when reaching timeout. If the timer has a valid interval, this timer
    /// will be set again with the interval when reaching timeout.
    pub(crate) fn set_timeout(&mut self, timeout: Timeout) {
        let expired_time = match timeout {
            Timeout::After(timeout) => {
                let now = self.timer.timer_manager.clock.read_time();
                now + timeout
            }
            Timeout::When(timeout) => timeout,
        };

        let timer_weak = Arc::downgrade(self.timer);
        let new_timer_callback = Arc::new(TimerCallback::new(expired_time, timer_weak));

        let previous = self.inner.timer_callback.upgrade();
        if let Some(timer_callback) = &previous {
            timer_callback.cancel();
        }

        self.inner.timer_callback = Arc::downgrade(&new_timer_callback);
        self.timer
            .timer_manager
            .insert(new_timer_callback, previous.as_ref());
    }

    /// Cancels the currently set `TimerCallback`.
    ///
    /// Once cancelled, the current `TimerCallback` will not be triggered again.
    pub(crate) fn cancel(&self) {
        if let Some(timer_callback) = self.inner.timer_callback.upgrade() {
            timer_callback.cancel();
            self.timer.timer_manager.remove_cancelled(&timer_callback);
        }
    }

    /// Returns the current expired time of this timer.
    pub(crate) fn expired_time(&self) -> Duration {
        let timer_callback = self.inner.timer_callback.upgrade();
        timer_callback
            .and_then(|callback| (!callback.is_cancelled()).then_some(callback.expired_time))
            .unwrap_or(Duration::ZERO)
    }

    /// Returns the remain time to expiration of this timer.
    ///
    /// If the timer has not been set, this method
    /// will return `Duration::ZERO`.
    pub(crate) fn remain(&self) -> Duration {
        let now = self.timer.timer_manager.clock.read_time();
        let expired_time = self.expired_time();
        if expired_time > now {
            expired_time - now
        } else {
            Duration::ZERO
        }
    }

    /// Returns the interval time of the current timer.
    pub(crate) fn interval(&self) -> Duration {
        self.inner.interval
    }
}

impl Timer {
    /// Creates a `Timer` instance from a [`TimerManager`].
    /// This timer will be managed by the `TimerManager`.
    ///
    /// Note that if the callback instructions involves sleep, users should put these instructions
    /// into something like `WorkQueue` to avoid sleeping during system timer interruptions.
    fn new<F>(registered_callback: F, timer_manager: Arc<TimerManager>) -> Arc<Self>
    where
        F: Fn(TimerGuard) + Send + Sync + 'static,
    {
        Arc::new(Self {
            inner: SpinLock::new(TimerInner::default()),
            timer_manager,
            registered_callback: Box::new(registered_callback),
        })
    }

    /// Locks the timer and returns a [`TimerGuard`] for exclusive access.
    pub(crate) fn lock(self: &Arc<Self>) -> TimerGuard<'_> {
        TimerGuard {
            inner: self.inner.disable_irq().lock(),
            timer: self,
        }
    }

    /// Returns a reference to the [`TimerManager`] which manages
    /// the current timer.
    pub(crate) fn timer_manager(&self) -> &Arc<TimerManager> {
        &self.timer_manager
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(callback) = self.inner.get_mut().timer_callback.upgrade()
            && !callback.is_cancelled()
        {
            let _irq = ostd::irq::disable_local();
            callback.cancel();
            self.timer_manager.remove_cancelled(&callback);
        }
    }
}

/// `TimerManager` is used to create timers and manage their expiries. It holds a clock and can
/// create [`Timer`]s based on this clock.
///
/// These created `Timer`s will hold an `Arc` pointer to this manager, hence this manager
/// will be actually dropped after all the created timers have been dropped.
pub(crate) struct TimerManager {
    clock: Arc<dyn Clock>,
    timer_callbacks: SpinLock<BTreeMap<(Duration, usize), Arc<TimerCallback>>>,
    has_callbacks: AtomicBool,
    wall_clock: bool,
}

static ACTIVE_CPU_QUEUES: AtomicUsize = AtomicUsize::new(0);

impl Drop for TimerManager {
    fn drop(&mut self) {
        if !self.wall_clock && *self.has_callbacks.get_mut() {
            ACTIVE_CPU_QUEUES.fetch_sub(1, Ordering::Release);
        }
    }
}

impl TimerManager {
    pub(crate) fn any_cpu_timers() -> bool {
        ACTIVE_CPU_QUEUES.load(Ordering::Acquire) != 0
    }

    // Called under the queue lock. Cancelled entries count until removed.
    fn set_active(&self, active: bool) {
        if self.has_callbacks.load(Ordering::Relaxed) == active {
            return;
        }
        self.has_callbacks.store(active, Ordering::Release);
        if !self.wall_clock {
            if active {
                ACTIVE_CPU_QUEUES.fetch_add(1, Ordering::Release);
            } else {
                ACTIVE_CPU_QUEUES.fetch_sub(1, Ordering::Release);
            }
        }
    }

    /// Creates a `TimerManager` instance from a clock.
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Arc<Self> {
        Self::new_with_clock(clock, false)
    }

    /// Creates a manager whose timers advance even when the current task does not run.
    pub(crate) fn new_wall(clock: Arc<dyn Clock>) -> Arc<Self> {
        Self::new_with_clock(clock, true)
    }

    fn new_with_clock(clock: Arc<dyn Clock>, wall_clock: bool) -> Arc<Self> {
        Arc::new(Self {
            clock,
            timer_callbacks: SpinLock::new(BTreeMap::new()),
            has_callbacks: AtomicBool::new(false),
            wall_clock,
        })
    }

    /// Returns the clock associated with this timer manager.
    pub(crate) fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Returns whether a given `timeout` is expired.
    pub(crate) fn is_expired_timeout(&self, timeout: &Timeout) -> bool {
        match timeout {
            Timeout::After(duration) => *duration == Duration::ZERO,
            Timeout::When(duration) => {
                let now = self.clock.read_time();
                now >= *duration
            }
        }
    }

    fn insert(&self, timer_callback: Arc<TimerCallback>, previous: Option<&Arc<TimerCallback>>) {
        let mut callbacks = self.timer_callbacks.disable_irq().lock();
        let head_changed = self.notifies_deadline()
            && callbacks.first_key_value().is_none_or(|(_, head)| {
                head.is_cancelled() || timer_callback.expired_time < head.expired_time
            });
        if callbacks.is_empty() {
            self.set_active(true);
        }
        if let Some(previous) = previous {
            callbacks.remove(&previous.key());
        }
        callbacks.insert(timer_callback.key(), timer_callback);
        if head_changed {
            // Keep IRQs disabled via TimerGuard, but release the queue before
            // the combiner reads its head.
            drop(callbacks);
            self.deadline_changed();
        }
    }

    fn notifies_deadline(&self) -> bool {
        if self.wall_clock {
            ostd::timer::event_timer_enabled()
        } else {
            ostd::timer::cpu_runtime_enabled()
        }
    }

    fn deadline_changed(&self) {
        if self.wall_clock {
            crate::time::softirq::rearm_wall_timer();
        } else {
            crate::time::cpu_runtime::rearm_current();
        }
    }

    fn remove_cancelled(&self, timer: &Arc<TimerCallback>) {
        let mut callbacks = self.timer_callbacks.disable_irq().lock();
        let head_changed = self.notifies_deadline()
            && callbacks
                .first_key_value()
                .is_some_and(|(_, head)| Arc::ptr_eq(head, timer));
        callbacks.remove(&timer.key());
        if callbacks.is_empty() {
            self.set_active(false);
        }
        drop(callbacks);
        if head_changed {
            self.deadline_changed();
        }
    }

    #[cfg(target_arch = "x86_64")]
    pub(crate) fn next_delay(&self) -> Option<Duration> {
        self.next_expiration()
            .map(|expiry| expiry.saturating_sub(self.clock.read_time()))
    }

    /// Returns the first live deadline without reading or flushing the clock.
    pub(crate) fn next_expiration(&self) -> Option<Duration> {
        // An empty queue is common on task switches. The first insertion
        // publishes the change before notifying the deadline owner.
        if !self.has_callbacks.load(Ordering::Acquire) {
            return None;
        }
        let mut callbacks = self.timer_callbacks.disable_irq().lock();
        while callbacks
            .first_key_value()
            .is_some_and(|(_, timer)| timer.is_cancelled())
        {
            callbacks.pop_first();
        }
        if callbacks.is_empty() {
            self.set_active(false);
        }
        callbacks
            .first_key_value()
            .map(|(_, timer)| timer.expired_time)
    }

    /// Checks and processes the managed timers.
    ///
    /// If any of the timers have timed out, call the corresponding callback functions.
    pub(crate) fn process_expired_timers(&self) {
        // Busy SMP ticks visit several CPU clocks even with no timers armed.
        // A concurrent first insertion is covered by the next tick or rearm.
        if !self.has_callbacks.load(Ordering::Acquire) {
            return;
        }
        let callbacks = {
            let mut timeout_list = self.timer_callbacks.disable_irq().lock();
            if timeout_list.is_empty() {
                return;
            }

            let now = self.clock.read_time();
            if timeout_list
                .first_key_value()
                .is_none_or(|((when, _), _)| *when > now)
            {
                return;
            }
            // An Arc address cannot equal usize::MAX. Keep all equal deadlines
            // in this batch and invoke callbacks outside the queue lock.
            if timeout_list
                .last_key_value()
                .is_some_and(|((when, _), _)| *when <= now)
            {
                self.set_active(false);
                core::mem::take(&mut *timeout_list)
            } else {
                let future = timeout_list.split_off(&(now, usize::MAX));
                core::mem::replace(&mut *timeout_list, future)
            }
        };

        for callback in callbacks.into_values() {
            callback.call();
        }
    }

    /// Creates an [`Timer`], which will be managed by this `TimerManager`.
    pub(crate) fn create_timer<F>(self: &Arc<Self>, function: F) -> Arc<Timer>
    where
        F: Fn(TimerGuard) + Send + Sync + 'static,
    {
        Timer::new(function, self.clone())
    }
}

/// A `TimerCallback` can be used to execute a timer callback function.
struct TimerCallback {
    expired_time: Duration,
    timer: Weak<Timer>,
    is_cancelled: AtomicBool,
}

impl TimerCallback {
    // The queue owns the Arc, so its address stays unique until removal.
    fn key(self: &Arc<Self>) -> (Duration, usize) {
        (self.expired_time, Arc::as_ptr(self) as usize)
    }

    /// Creates an instance of `TimerCallback`.
    fn new(timeout: Duration, timer: Weak<Timer>) -> Self {
        Self {
            expired_time: timeout,
            timer,
            is_cancelled: AtomicBool::new(false),
        }
    }

    /// Cancels a `TimerCallback`. If the callback function has not been called,
    /// it will never be called again.
    fn cancel(&self) {
        self.is_cancelled.store(true, Ordering::Release);
    }

    // Returns whether the `TimerCallback` is cancelled.
    fn is_cancelled(&self) -> bool {
        self.is_cancelled.load(Ordering::Acquire)
    }

    fn call(&self) {
        let Some(timer) = self.timer.upgrade() else {
            return;
        };

        let mut timer_guard = timer.lock();

        if self.is_cancelled() {
            // The callback is cancelled.
            return;
        }

        let interval = timer_guard.interval();
        if interval != Duration::ZERO {
            timer_guard.set_timeout(Timeout::After(interval));
        }

        // Pass the `timer_guard` guard to the callback, allowing it to prevent race conditions.
        // The callback may choose to use the guard or drop it if not needed.
        (timer.registered_callback)(timer_guard);
    }
}

#[cfg(ktest)]
mod tests {
    use super::*;
    use ostd::prelude::ktest;

    struct FixedClock;

    impl Clock for FixedClock {
        fn read_time(&self) -> Duration {
            Duration::from_secs(1)
        }
    }

    #[ktest]
    fn cancel_behind_live_deadline() {
        let manager = TimerManager::new_wall(Arc::new(FixedClock));
        let head = manager.create_timer(|_| panic!("early expiration"));
        head.lock()
            .set_timeout(Timeout::When(Duration::from_secs(2)));
        let other = manager.create_timer(|_| panic!("cancelled timer fired"));
        for i in 0..1024 {
            other
                .lock()
                .set_timeout(Timeout::After(Duration::from_secs(120 + i)));
        }
        assert_eq!(manager.timer_callbacks.disable_irq().lock().len(), 2);
        other.lock().cancel();
        assert_eq!(manager.timer_callbacks.disable_irq().lock().len(), 1);
        drop(head);
        assert_eq!(manager.next_expiration(), None);
        other.lock().set_timeout(Timeout::After(Duration::ZERO));
        let (_, detached) = manager
            .timer_callbacks
            .disable_irq()
            .lock()
            .pop_first()
            .unwrap();
        other
            .lock()
            .set_timeout(Timeout::After(Duration::from_secs(5)));
        detached.call();
        assert_eq!(manager.next_expiration(), Some(Duration::from_secs(6)));
        drop(other);
        assert!(!manager.has_callbacks.load(Ordering::Acquire));
    }
}
