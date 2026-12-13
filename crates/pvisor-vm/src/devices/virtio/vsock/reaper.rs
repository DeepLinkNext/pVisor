use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::proxy::Proxy;
use crossbeam_channel::{Receiver, RecvTimeoutError};

pub type ProxyMap = Arc<RwLock<HashMap<u64, Mutex<Box<dyn Proxy>>>>>;
pub(super) const TIMEOUT: Duration = Duration::new(5, 0);

pub(super) enum ReaperMessage {
    Release(u64),
    Stop,
}

pub struct ReaperThread {
    stop: Arc<AtomicBool>,
    receiver: Receiver<ReaperMessage>,
    proxy_map: ProxyMap,
    released_map: HashMap<u64, Instant>,
}

impl ReaperThread {
    pub(super) fn new(
        receiver: Receiver<ReaperMessage>,
        proxy_map: ProxyMap,
        stop: Arc<AtomicBool>,
    ) -> Self {
        Self {
            stop,
            receiver,
            proxy_map,
            released_map: HashMap::new(),
        }
    }

    fn check_expiration(&mut self) -> Option<Instant> {
        let mut next = None;
        let mut expired: Vec<u64> = Vec::new();
        let now = Instant::now();

        for (id, released) in &self.released_map {
            let deadline = *released + TIMEOUT;
            if deadline <= now {
                expired.push(*id);
            } else {
                next = Some(deadline.min(next.unwrap_or(deadline)));
            }
        }

        if !expired.is_empty() {
            let mut pmap = self.proxy_map.write().unwrap();
            for id in expired {
                debug!("removing proxy: {id}");
                pmap.remove(&id);
                self.released_map.remove(&id);
            }
            debug!("remaining proxies: {}", pmap.len());
        }

        next
    }

    fn work(mut self) -> Self {
        loop {
            if self.stop.load(Ordering::Acquire) {
                return self;
            }
            let message = match self.check_expiration() {
                Some(deadline) => self.receiver.recv_deadline(deadline),
                None => self
                    .receiver
                    .recv()
                    .map_err(|_| RecvTimeoutError::Disconnected),
            };
            match message {
                Ok(ReaperMessage::Release(id)) => {
                    self.released_map.insert(id, Instant::now());
                }
                Ok(ReaperMessage::Stop) | Err(RecvTimeoutError::Disconnected) => return self,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    pub(super) fn drain_releases(&mut self) {
        for message in self.receiver.try_iter() {
            if let ReaperMessage::Release(id) = message {
                self.released_map.insert(id, Instant::now());
            }
        }
    }

    pub(super) fn reservations(&self) -> impl Iterator<Item = (u64, Duration)> + '_ {
        self.released_map
            .iter()
            .map(|(&id, start)| (id, TIMEOUT.saturating_sub(start.elapsed())))
    }

    pub(super) fn reserve(&mut self, id: u64, remaining: Duration) {
        self.released_map
            .insert(id, Instant::now() - (TIMEOUT - remaining));
    }

    pub(super) fn pending(&self) -> (usize, usize) {
        (self.released_map.len(), self.receiver.len())
    }

    pub fn run(self) -> JoinHandle<Self> {
        thread::Builder::new()
            .name("vsock reaper".into())
            .spawn(move || self.work())
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    fn expiration_tracks_the_earliest_live_reservation() {
        let (_tx, rx) = crossbeam_channel::unbounded();
        let mut reaper = ReaperThread::new(rx, ProxyMap::default(), Arc::default());
        assert_eq!(reaper.check_expiration(), None);
        let now = Instant::now();
        reaper.released_map.insert(1, now);
        reaper.released_map.insert(2, now - Duration::from_secs(1));
        reaper.released_map.insert(3, now - TIMEOUT);
        assert_eq!(
            reaper.check_expiration(),
            Some(now + TIMEOUT - Duration::from_secs(1))
        );
        assert_eq!(reaper.pending(), (2, 0));
    }

    #[rstest::rstest]
    #[case::idle(false)]
    #[case::pending(true)]
    fn stop_interrupts_wait_and_preserves_releases_across_thaw(#[case] pending: bool) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut reaper = ReaperThread::new(rx, ProxyMap::default(), Arc::default());
        if pending {
            reaper.reserve(1, TIMEOUT);
        }
        let (done, result) = crossbeam_channel::bounded(1);
        let worker = thread::spawn(move || done.send(reaper.work()).unwrap());
        tx.send(ReaperMessage::Stop).unwrap();
        tx.send(ReaperMessage::Release(2)).unwrap();
        let mut parked = result.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
        parked.drain_releases();
        assert_eq!(parked.pending(), (1 + usize::from(pending), 0));
        assert!(parked.released_map.contains_key(&2));
    }
}
