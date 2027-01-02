use super::{Changes, LsmStage, Revision, invalid};
use std::{
    io,
    time::{SystemTime, UNIX_EPOCH},
};

// Youngest layer first: (branch birth revision, exclusive physical bound).
pub(super) type View = Vec<(u64, u64)>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Edit,
    Fork,
    Baseline,
    Pack([u8; 32]),
    Delta([u8; 32]),
}

pub(super) struct Commit {
    pub parent: u64,
    pub time_ms: Option<u64>,
    pub kind: Kind,
    pub source: Option<Revision>,
}

impl Commit {
    pub fn new(parent: Revision, kind: Kind, source: Option<Revision>) -> io::Result<Self> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        Ok(Self {
            parent: parent.number,
            time_ms: Some(now.as_millis().try_into().map_err(io::Error::other)?),
            kind,
            source,
        })
    }
}

pub(super) struct Published {
    pub revision: Revision,
    pub bound: u64,
    pub branch: u64,
    pub clock_ok: bool,
    pub commit: Commit,
}

impl Published {
    pub fn genesis(revision: Revision) -> Self {
        Self {
            revision,
            branch: 0,
            clock_ok: true,
            bound: 0,
            commit: Commit {
                parent: 0,
                time_ms: None,
                kind: Kind::Edit,
                source: None,
            },
        }
    }
}

impl LsmStage {
    /// Stable birth receipt of this branch. The main branch starts at
    /// genesis; for a child its birth record references a fixed parent.
    pub fn branch_root(&self, revision: Revision) -> io::Result<Revision> {
        self.revision(self.published(revision)?.branch)
    }

    /// Current head of the branch containing `revision`. Does not follow children.
    pub fn branch_head(&self, revision: Revision) -> io::Result<Revision> {
        Ok(self.heads[&self.published(revision)?.branch])
    }

    /// Resolve an exact store-wide revision number. This is not authorization:
    /// runtimes must restrict selectors to the caller's published revisions.
    pub fn revision(&self, number: u64) -> io::Result<Revision> {
        usize::try_from(number)
            .ok()
            .and_then(|n| self.history.get(n))
            .map(|entry| entry.revision)
            .ok_or_else(|| invalid("unknown stage revision number"))
    }

    /// Previous state on this timeline, including the fixed base of a fork.
    pub fn parent(&self, revision: Revision) -> io::Result<Option<Revision>> {
        let entry = self.published(revision)?;
        (revision.number != 0)
            .then(|| self.revision(entry.commit.parent))
            .transpose()
    }

    /// Host commit timestamp in Unix milliseconds. Genesis and legacy records
    /// have no timestamp. File metadata is never used to infer one.
    pub fn committed_at(&self, revision: Revision) -> io::Result<Option<u64>> {
        Ok(self.published(revision)?.commit.time_ms)
    }

    /// Select the last commit no later than `time_ms` on the ancestry ending
    /// at `tip`. Reject clock reversal and uncovered time ranges.
    pub fn at_time(&self, tip: Revision, time_ms: u64) -> io::Result<Revision> {
        let mut cut = self.published(tip)?;
        if !cut.clock_ok {
            return Err(invalid("stage clock moved backwards; select a revision"));
        }
        loop {
            // Never search beyond a pinned ancestor, even at equal timestamps.
            if cut.commit.time_ms.is_some_and(|time| time <= time_ms) {
                return Ok(cut.revision);
            }
            let range = (cut.branch, 0, 0)..=(cut.branch, time_ms, u64::MAX);
            if let Some((_, revision)) = self
                .times
                .range(range)
                .rev()
                .find(|(_, revision)| revision.number <= cut.revision.number)
            {
                return Ok(*revision);
            }
            if cut.branch == 0 {
                return Err(invalid("no stage revision at requested time"));
            }
            let parent = self.history[cut.branch as usize].commit.parent;
            cut = &self.history[parent as usize];
        }
    }

    pub(super) fn view(&self, revision: Revision) -> io::Result<View> {
        let mut entry = self.published(revision)?;
        let mut layers = Vec::new();
        loop {
            layers.push((entry.branch, entry.bound));
            let birth = &self.history[entry.branch as usize].commit;
            if !matches!(birth.kind, Kind::Fork | Kind::Delta(_)) {
                return Ok(layers);
            }
            // Follow the branch's birth record, never its parent's moving head.
            entry = &self.history[birth.parent as usize];
        }
    }

    pub(super) fn check_range(&self, base: Revision, tip: Revision) -> io::Result<()> {
        self.published(base)?;
        let mut cursor = tip;
        while cursor.number > base.number {
            cursor = self
                .parent(cursor)?
                .ok_or_else(|| invalid("missing range parent"))?;
            if cursor == base {
                return Ok(());
            }
        }
        Err(invalid(
            "baseline requires a strict ancestor of the selected tip",
        ))
    }

    // At publication the caller builds the record directly from the source
    // view. On recovery verify the persisted map before installing its root.
    pub(super) fn verify_baseline(&self, commit: &Commit, changes: &Changes) -> io::Result<()> {
        let tip = commit
            .source
            .ok_or_else(|| invalid("missing baseline source"))?;
        let visible = self.index.entries(&self.view(tip)?)?;
        if visible.len() != changes.len()
            || visible
                .iter()
                .any(|(name, extent)| changes.get(name).and_then(Option::as_ref) != Some(extent))
        {
            return Err(invalid("baseline differs from its source revision"));
        }
        Ok(())
    }

    pub(super) fn validate(&self, commit: &Commit, changes: &Changes) -> io::Result<u64> {
        let parent = self.revision(commit.parent)?;
        match commit.kind {
            Kind::Edit => {
                if self.branch_head(parent)? != parent {
                    return Err(invalid("stale stage branch head"));
                }
                self.index.validate(changes, &self.view(parent)?)?;
                return Ok(self.published(parent)?.branch);
            }
            Kind::Fork => {
                if !changes.is_empty() || commit.source.is_some() {
                    return Err(invalid("fork requires an empty delta"));
                }
            }
            Kind::Delta(_) => {
                self.require_pack(parent)?;
                if !changes.is_empty() {
                    return Err(invalid("delta cannot contain inline edits"));
                }
                if let Some(tip) = commit.source {
                    self.check_range(parent, tip)?;
                }
            }
            Kind::Baseline | Kind::Pack(_) => {
                if matches!(commit.kind, Kind::Pack(_)) && !changes.is_empty() {
                    return Err(invalid("pack cannot contain inline edits"));
                }
                let tip = commit
                    .source
                    .ok_or_else(|| invalid("missing baseline source"))?;
                self.check_range(parent, tip)?;
            }
        }
        self.latest()
            .number
            .checked_add(1)
            .ok_or_else(|| invalid("revision overflow"))
    }
}
