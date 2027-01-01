use super::contracts::{
    PressureConfig as Config, PressureEntry as Entry, PressureRecoveryBlocked as RecoveryBlocked,
    PressureResidentMemoryAccounting as ResidentMemoryAccounting, PressureSnapshot as Snapshot,
    PressureState as State,
};
use anyhow::{Result, ensure};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Offload(String),
    Resume(String),
}

// Grants spend sampled capacity only. Offload estimates never change this budget.
struct Budget {
    committed: u64,
    startup: u64,
}

struct Shortage {
    physical: u64,
    committed: u64,
}

impl Shortage {
    fn account_offload(&mut self, charge: u64, reservation: u64) {
        self.physical = self.physical.saturating_sub(charge);
        self.committed = self
            .committed
            .saturating_sub(charge.saturating_add(reservation));
    }
}

pub(super) struct Policy {
    pub(super) snapshot: Snapshot,
    pub(super) config: Config,
    admission: VecDeque<String>,
    requests: VecDeque<String>,
    uncertain_writebacks: std::collections::BTreeSet<String>,
    // Do not spend every free writeback slot on the same fragmented waiter.
    refused_this_wait: std::collections::BTreeSet<String>,
    pressure: bool,
}

impl Policy {
    pub(super) fn new(config: Config) -> Result<Self> {
        ensure!(
            config.low_bytes > 0
                && config.low_bytes < config.high_bytes
                && config.high_bytes <= config.memory_bytes,
            "invalid memory watermarks"
        );
        ensure!(
            config.max_writebacks <= 16,
            "writeback ceiling must be between 0 and 16"
        );
        ensure!(
            config
                .waiting_memory_margin_bytes
                .is_none_or(|bytes| bytes > 0 && bytes <= config.memory_bytes),
            "invalid waiting memory margin"
        );
        ensure!(
            config.resident_memory_accounting != ResidentMemoryAccounting::Measured
                || config.waiting_memory_margin_bytes.is_none(),
            "measured resident accounting cannot use a waiting memory margin"
        );
        ensure!(
            !config.recovery_reclaim
                || config.resident_memory_accounting == ResidentMemoryAccounting::Measured,
            "recovery reclaim requires measured resident accounting"
        );
        ensure!(
            !config.allow_uncapped_vm
                || config.resident_memory_accounting == ResidentMemoryAccounting::Measured,
            "uncapped VM leaves require measured accounting"
        );
        Ok(Self {
            snapshot: Snapshot {
                instance: uuid::Uuid::new_v4().to_string(),
                entries: BTreeMap::new(),
                writebacks: 0,
                measured_bytes: None,
                recovery_blocked: None,
                recovery_reclaim: None,
                error: None,
            },
            config,
            admission: VecDeque::new(),
            requests: VecDeque::new(),
            uncertain_writebacks: Default::default(),
            refused_this_wait: Default::default(),
            pressure: false,
        })
    }

    pub(super) fn reserve(&mut self, id: String, bytes: u64) -> Result<()> {
        ensure!(uuid::Uuid::parse_str(&id).is_ok(), "ID must be a UUID");
        ensure!(
            bytes > 0 && bytes <= self.config.memory_bytes,
            "invalid reservation"
        );
        if let Some(e) = self.snapshot.entries.get(&id) {
            ensure!(
                e.memory_bytes == bytes && e.state != State::Released,
                "ID already used"
            );
            return Ok(());
        }
        ensure!(
            self.snapshot.entries.len() < 1024,
            "registry capacity reached"
        );
        self.snapshot.entries.insert(
            id.clone(),
            Entry {
                memory_bytes: bytes,
                state: State::AdmissionQueued,
                token: None,
                error: None,
            },
        );
        self.admission.push_back(id);
        Ok(())
    }

    pub(super) fn bound(&mut self, id: &str) -> Result<()> {
        let e = self.entry(id)?;
        ensure!(e.state == State::Admitted, "VM is not admitted");
        e.state = State::Active;
        Ok(())
    }

    pub(super) fn wait(&mut self, id: &str, token: Option<String>) -> Result<()> {
        let e = self.entry(id)?;
        ensure!(
            (e.state == State::Active && token.is_none())
                || (e.state == State::Ready && e.token == token && token.is_some()),
            "wait requires the current execution permit"
        );
        e.state = State::Waiting;
        e.token = None;
        self.refused_this_wait.remove(id);
        Ok(())
    }

    pub(super) fn acquire(&mut self, id: &str, token: String) -> Result<()> {
        ensure!(
            uuid::Uuid::parse_str(&token).is_ok(),
            "request token must be a UUID"
        );
        let e = self.entry(id)?;
        if e.token.as_deref() == Some(&token) {
            return Ok(());
        }
        ensure!(e.token.is_none(), "another request already owns this VM");
        e.state = match e.state {
            State::Waiting => State::Queued,
            State::Offloaded => State::RestoreQueued,
            State::Offloading => State::Offloading,
            _ => anyhow::bail!("VM is not at a safe wait boundary"),
        };
        e.token = Some(token);
        self.requests.push_back(id.to_owned());
        Ok(())
    }

    pub(super) fn release(&mut self, id: &str) -> Result<()> {
        let state = self.entry(id)?.state;
        ensure!(
            !matches!(state, State::Binding | State::Offloading | State::Restoring),
            "control still in flight"
        );
        if self.uncertain_writebacks.remove(id) {
            self.snapshot.writebacks -= 1;
        }
        self.refused_this_wait.remove(id);
        self.entry(id)?.state = State::Released;
        self.admission.retain(|v| v != id);
        self.requests.retain(|v| v != id);
        Ok(())
    }

    fn entry(&mut self, id: &str) -> Result<&mut Entry> {
        self.snapshot
            .entries
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("unknown VM"))
    }

    fn measured(&self) -> bool {
        self.config.resident_memory_accounting == ResidentMemoryAccounting::Measured
    }

    // Queued residents may already hold a margin. Restores start with no reservation.
    fn request_extra(&self, e: &Entry, charge: u64) -> u64 {
        if e.state == State::Queued && self.measured() {
            return 0;
        }
        e.memory_bytes
            .saturating_sub(charge)
            .saturating_sub(reservation_top_up(e, charge, &self.config))
    }

    /// Capacity for one quiescent VM to regain its full execution allowance.
    /// It is a new-admission fence, not a second reservation on Acquire.
    fn wake_headroom(&self, charges: &BTreeMap<String, u64>) -> u64 {
        self.snapshot
            .entries
            .iter()
            .filter_map(|(id, e)| {
                if self.measured() {
                    // Resident tools do not need a second full reservation.
                    // Preserve one recovery allowance before admitting new VMs,
                    // including offloads whose acknowledgement is still pending.
                    matches!(
                        e.state,
                        State::Offloading | State::Offloaded | State::RestoreQueued
                    )
                    .then(|| e.memory_bytes.saturating_sub(charges[id]))
                } else if self.config.waiting_memory_margin_bytes.is_some() {
                    matches!(
                        e.state,
                        State::Waiting
                            | State::Queued
                            | State::Offloading
                            | State::Offloaded
                            | State::RestoreQueued
                    )
                    .then(|| self.request_extra(e, charges[id]))
                } else {
                    matches!(e.state, State::Offloaded | State::RestoreQueued)
                        .then_some(e.memory_bytes)
                }
            })
            .max()
            .unwrap_or(0)
    }

    /// Include actual parent charge once, then top up state-specific commitments.
    /// Offloaded pages/cache remain in measured charge; reclaim report byte counts
    /// never become an accounting credit. Missing samples stop every grant.
    pub(super) fn plan(
        &mut self,
        parent: u64,
        charges: &BTreeMap<String, u64>,
    ) -> Result<Vec<Action>> {
        self.snapshot.recovery_blocked = None;
        let mut budget = self.sample_budget(parent, charges)?;
        self.snapshot.measured_bytes = Some(parent);
        self.snapshot.error = None;
        if self
            .snapshot
            .entries
            .values()
            .any(|e| e.state == State::Failed)
        {
            return Ok(Vec::new());
        }
        if parent >= self.config.high_bytes {
            self.pressure = true;
        } else if parent <= self.config.low_bytes {
            self.pressure = false;
        }

        let mut actions = Vec::new();
        let blocked_request = self.grant_requests(&mut budget, charges, &mut actions)?;
        let blocked_create = self.admit(&mut budget, charges)?;
        if self.pressure || blocked_request.is_some() || blocked_create.is_some() {
            // A queued request always takes precedence over new admission.
            let extra = blocked_request.or(blocked_create).unwrap_or(0);
            let shortage = self.shortage(parent, &budget, extra);
            self.select_offloads(shortage, charges, blocked_create.is_some(), &mut actions);
            if let Some(extra) = blocked_request {
                self.report_blocked_restore(budget.committed, extra, &actions)?;
            }
        }
        Ok(actions)
    }

    fn sample_budget(&self, parent: u64, charges: &BTreeMap<String, u64>) -> Result<Budget> {
        let mut committed = parent;
        let mut startup_top_up = 0u64;
        for (id, e) in &self.snapshot.entries {
            if matches!(e.state, State::AdmissionQueued | State::Released) {
                continue;
            }
            let charge = if e.state == State::Admitted {
                0
            } else {
                *charges
                    .get(id)
                    .ok_or_else(|| anyhow::anyhow!("missing charge for {id}"))?
            };
            let top_up = reservation_top_up(e, charge, &self.config);
            committed = committed
                .checked_add(top_up)
                .ok_or_else(|| anyhow::anyhow!("memory accounting overflow"))?;
            if matches!(e.state, State::Admitted | State::Binding) {
                startup_top_up += top_up; // Bounded by checked committed above.
            }
        }
        Ok(Budget {
            committed,
            startup: startup_top_up,
        })
    }

    /// Return the unmet head's demand, including zero if already over budget.
    fn grant_requests(
        &mut self,
        budget: &mut Budget,
        charges: &BTreeMap<String, u64>,
        actions: &mut Vec<Action>,
    ) -> Result<Option<u64>> {
        while let Some(id) = self.requests.front().cloned() {
            let e = &self.snapshot.entries[&id];
            match e.state {
                State::Queued | State::RestoreQueued => {}
                State::Offloading | State::Restoring | State::Failed => break,
                _ => anyhow::bail!("invalid request queue state"),
            }
            let extra = self.request_extra(e, charges[&id]);
            if !fits(budget.committed, extra, self.config.memory_bytes) {
                return Ok(Some(extra));
            }
            budget.committed += extra;
            if e.state == State::RestoreQueued {
                self.entry(&id)?.state = State::Restoring;
                actions.push(Action::Resume(id));
                break;
            }
            self.entry(&id)?.state = State::Ready;
            self.requests.pop_front();
        }
        // A resident measured-mode request needs no native control or full
        // execution top-up. Let it pass a still-offloading head only when that
        // head's recovery allowance also fits. Recovery order and the head's
        // token are unchanged; native Restoring still fences followers.
        if self.measured()
            && let Some(head) = self.requests.front()
            && self.snapshot.entries[head].state == State::Offloading
            && fits(
                budget.committed,
                self.snapshot.entries[head]
                    .memory_bytes
                    .saturating_sub(charges[head]),
                self.config.memory_bytes,
            )
        {
            self.requests.retain(|id| {
                let Some(e) = self.snapshot.entries.get_mut(id) else {
                    return true;
                };
                if e.state == State::Queued {
                    e.state = State::Ready;
                    false
                } else {
                    true
                }
            });
        }
        Ok(None)
    }

    fn admit(
        &mut self,
        budget: &mut Budget,
        charges: &BTreeMap<String, u64>,
    ) -> Result<Option<u64>> {
        if !self.requests.is_empty() || self.admission.is_empty() {
            return Ok(None);
        }
        // Reserve one wake for admission only. A restore spends its own allowance.
        let headroom = self.wake_headroom(charges);
        if self.snapshot.writebacks == 0 && !(self.pressure && self.measured()) {
            while let Some(id) = self.admission.front().cloned() {
                let bytes = self.snapshot.entries[&id].memory_bytes;
                if !budget
                    .committed
                    .checked_add(bytes)
                    .is_some_and(|next| fits(next, headroom, self.config.memory_bytes))
                {
                    break;
                }
                budget.committed += bytes;
                budget.startup += bytes;
                self.entry(&id)?.state = State::Admitted;
                self.admission.pop_front();
            }
        }
        Ok(self.admission.front().map(|id| {
            self.snapshot.entries[id]
                .memory_bytes
                .saturating_add(headroom)
        }))
    }

    fn shortage(&self, parent: u64, budget: &Budget, extra: u64) -> Shortage {
        // If Bind alone will close the gap, wait instead of offloading resident peers.
        let awaiting_startup = self.measured()
            && !self.pressure
            && budget.startup > 0
            && fits(
                budget.committed - budget.startup,
                extra,
                self.config.memory_bytes,
            );
        Shortage {
            physical: if self.pressure {
                parent.saturating_sub(self.config.low_bytes)
            } else {
                0
            },
            committed: if awaiting_startup {
                0
            } else {
                budget
                    .committed
                    .saturating_add(extra)
                    .saturating_sub(self.config.memory_bytes)
            },
        }
    }

    fn select_offloads(
        &mut self,
        mut need: Shortage,
        charges: &BTreeMap<String, u64>,
        blocked_create: bool,
        actions: &mut Vec<Action>,
    ) {
        let mut recovery = 0;
        for (id, e) in &self.snapshot.entries {
            if e.state == State::Offloading {
                let charge = charges[id];
                need.account_offload(charge, reservation_top_up(e, charge, &self.config));
            }
            if matches!(
                e.state,
                State::Offloading | State::Offloaded | State::RestoreQueued
            ) {
                recovery = recovery.max(e.memory_bytes);
            }
        }
        let creation = self
            .admission
            .front()
            .filter(|_| blocked_create && self.measured())
            .map(|id| self.snapshot.entries[id].memory_bytes);
        for (id, e) in &mut self.snapshot.entries {
            if self.snapshot.writebacks >= self.config.max_writebacks
                || (need.physical == 0 && need.committed == 0)
            {
                break;
            }
            // Reclaiming the blocked head cannot fund its own wake. Followers can help.
            if !matches!(e.state, State::Waiting | State::Queued)
                || self.requests.front() == Some(id)
                || self.refused_this_wait.contains(id)
            {
                continue;
            }
            // A measured admission must fit alongside one full recovery, including
            // the prospective victim. Physical pressure overrides that constraint.
            if need.physical == 0
                && creation.is_some_and(|bytes| {
                    !fits(
                        bytes,
                        recovery.max(e.memory_bytes),
                        self.config.memory_bytes,
                    )
                })
            {
                continue;
            }
            let charge = charges[id];
            let top_up = reservation_top_up(e, charge, &self.config);
            // An uncharged VM can relinquish a waiting margin, not physical bytes.
            if charge == 0
                && (self.config.waiting_memory_margin_bytes.is_none()
                    || top_up == 0
                    || need.committed == 0)
            {
                continue;
            }
            e.state = State::Offloading;
            recovery = recovery.max(e.memory_bytes);
            self.snapshot.writebacks += 1;
            need.account_offload(charge, top_up);
            actions.push(Action::Offload(id.clone()));
        }
    }

    fn report_blocked_restore(
        &mut self,
        committed: u64,
        extra: u64,
        actions: &[Action],
    ) -> Result<()> {
        let Some(id) = self.requests.front() else {
            return Ok(());
        };
        let e = &self.snapshot.entries[id];
        let deficit = committed
            .saturating_add(extra)
            .saturating_sub(self.config.memory_bytes);
        if e.state != State::RestoreQueued || deficit == 0 {
            return Ok(());
        }
        self.snapshot.recovery_blocked = Some(RecoveryBlocked {
            id: id.clone(),
            token: e
                .token
                .clone()
                .ok_or_else(|| anyhow::anyhow!("missing queued restore token"))?,
            deficit_bytes: deficit,
            reclaim_eligible: actions.is_empty()
                && self.snapshot.writebacks == 0
                && !self.snapshot.entries.values().any(|e| {
                    matches!(
                        e.state,
                        State::Admitted
                            | State::Binding
                            | State::Restoring
                            | State::Failed
                            | State::Waiting
                            | State::Queued
                            | State::Offloading
                    )
                }),
        });
        Ok(())
    }

    pub(super) fn refuse_offload(&mut self, id: String) {
        let Some(e) = self.snapshot.entries.get_mut(&id) else {
            self.snapshot.error = Some(format!("missing in-flight VM {id}"));
            return;
        };
        debug_assert_eq!(e.state, State::Offloading);
        self.snapshot.writebacks -= 1;
        // An Acquire may have arrived during preflight. Keep its token and FIFO
        // position, but the resident VM needs no restore or memory credit.
        e.state = if e.token.is_some() {
            State::Queued
        } else {
            State::Waiting
        };
        self.refused_this_wait.insert(id);
    }

    pub(super) fn finish(&mut self, action: Action, result: Result<()>) {
        let (id, offload) = match action {
            Action::Offload(id) => (id, true),
            Action::Resume(id) => (id, false),
        };
        let Some(e) = self.snapshot.entries.get_mut(&id) else {
            self.snapshot.error = Some(format!("missing in-flight VM {id}"));
            return;
        };
        match result {
            Ok(()) if offload => {
                self.snapshot.writebacks -= 1;
                e.state = if e.token.is_some() {
                    State::RestoreQueued
                } else {
                    State::Offloaded
                };
            }
            Ok(()) => {
                e.state = State::Ready;
                assert_eq!(self.requests.pop_front().as_deref(), Some(id.as_str()));
            }
            Err(error) => {
                e.state = State::Failed;
                e.error = Some(format!("{error:#}").chars().take(512).collect());
                if offload {
                    self.uncertain_writebacks.insert(id);
                }
            }
        }
    }
}

fn fits(committed: u64, extra: u64, budget: u64) -> bool {
    committed
        .checked_add(extra)
        .is_some_and(|total| total <= budget)
}

fn reservation_top_up(e: &Entry, charge: u64, config: &Config) -> u64 {
    let full = e.memory_bytes.saturating_sub(charge);
    if config.resident_memory_accounting == ResidentMemoryAccounting::Measured {
        return match e.state {
            State::Admitted | State::Binding | State::Restoring | State::Failed => full,
            _ => 0,
        };
    }
    match e.state {
        State::Offloaded | State::RestoreQueued => 0,
        State::Waiting | State::Queued | State::Offloading => config
            .waiting_memory_margin_bytes
            .map_or(full, |margin| full.min(margin)),
        _ => full,
    }
}
