//! Prepare the disposable filesystem used by the offline CLI approval exercise.
use pvisor_overlay_core::{OverlayCore, stage};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

fn main() -> io::Result<()> {
    let root = PathBuf::from(std::env::args_os().nth(1).expect("temporary exercise root"));
    let stage = root.join("stage");
    let upper = stage.join("upper");
    let journal = stage.join("preimages");
    stage::begin(&journal, stage::StageDurability::Strict)?;
    let core = OverlayCore::new_with_exclusions_and_preimages(
        vec![root.join("project")],
        upper.clone(),
        Some(stage.join("work")),
        vec![],
        Some(journal.clone()),
    )?;
    core.remove(Path::new("obsolete.txt"), false)?;
    core.create_file(Path::new("notes.txt"), 0o600, libc::O_WRONLY)?
        .write_all(b"not approved\n")?;
    drop(core);
    stage::seal(&upper, &journal)
}
