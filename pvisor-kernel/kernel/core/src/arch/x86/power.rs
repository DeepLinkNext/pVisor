// SPDX-License-Identifier: MPL-2.0

use ostd::{
    arch::{
        device::io_port::{ReadWriteAccess, WriteOnlyAccess},
        kernel::ACPI_INFO,
    },
    boot::boot_info,
    io::IoPort,
    power::ExitCode,
};
use spin::Once;

// ISA pvpanic: read the supported event bits, write the event to report.
const PVPANIC_PORT: u16 = 0x505;
const PVPANIC_PANICKED: u8 = 1;
static PVPANIC: Once<IoPort<u8, ReadWriteAccess>> = Once::new();
static ACPI_RESET_PORT_AND_VAL: Once<(IoPort<u8, WriteOnlyAccess>, u8)> = Once::new();

fn try_acpi_reset(_code: ExitCode) {
    // If possible, keep this method panic-free because it may be called by the panic handler.
    if let Some((port, val)) = ACPI_RESET_PORT_AND_VAL.get() {
        port.write(*val);
    }
}
// ACPI is attempted before legacy restart fallbacks, following Linux's x86 reset order.
// Reference: <https://elixir.bootlin.com/linux/v7.0/source/arch/x86/kernel/reboot.c#L657>
crate::register_restart_handler!(try_acpi_reset, crate::power::Priority::DEFAULT);

fn try_poweroff(code: ExitCode) {
    if matches!(code, ExitCode::Failure)
        && let Some(port) = PVPANIC.get()
    {
        port.write(PVPANIC_PANICKED);
    }
    ostd::arch::power::try_poweroff(code);
}
crate::register_poweroff_handler!(try_poweroff, crate::power::Priority::HIGH);

pub(super) fn init() {
    if boot_info()
        .kernel_cmdline
        .split_ascii_whitespace()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "pvisor_pvpanic=1")
        && let Ok(port) = IoPort::<u8, ReadWriteAccess>::acquire(PVPANIC_PORT)
    {
        let events = port.read();
        // An unmapped port can read back all ones.
        if events != u8::MAX && events & PVPANIC_PANICKED != 0 {
            PVPANIC.call_once(|| port);
        }
    }

    let acpi_info = ACPI_INFO.get().unwrap();

    if let Some((reset_port_num, reset_val)) = acpi_info.reset_port_and_val {
        if let Ok(reset_port) = IoPort::acquire(reset_port_num) {
            ACPI_RESET_PORT_AND_VAL.call_once(move || (reset_port, reset_val));
        } else {
            ostd::warn!("The reset port from ACPI is not available");
        }
    }
}
