//! Start embedded Asterinas on pVisor's serial console.
use pvisor_vm::api::{RuntimeSupport, VmBuilder, VmConfiguration, VmPlatform, VmRuntime};
use std::io;

fn main() -> io::Result<()> {
    if std::env::var("PVISOR_FIRMWARE").as_deref() != Ok("asterinas") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "set PVISOR_FIRMWARE=asterinas to run this probe",
        ));
    }
    VmPlatform::init_logging("warn");
    let mut vm = VmBuilder::new(1, 1024)?;
    vm.disable_implicit_init()?;
    vm.run(|_| Ok(()))
}
