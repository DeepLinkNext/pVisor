// SPDX-License-Identifier: MPL-2.0

//! `print` and `println` macros

use alloc::{collections::btree_map::BTreeMap, fmt, string::String, sync::Arc};
use core::fmt::Write;

use aster_console::AnyConsoleDevice;
use ostd::log::Level;

/// Prints the formatted arguments to the standard output.
pub fn _print(args: fmt::Arguments) {
    print_to(args, None);
}

pub(super) fn print_log(level: Level, args: fmt::Arguments) {
    let target = if level <= Level::Error {
        None
    } else {
        aster_console::system_console_name()
    };
    print_to(args, target);
}

fn print_to(args: fmt::Arguments, target: Option<&str>) {
    // Serialize complete records without allocating in low-memory diagnostics.
    let devices = aster_console::all_devices_lock();

    struct Printer<'a> {
        devices: &'a BTreeMap<String, Arc<dyn AnyConsoleDevice>>,
        selected: Option<&'a Arc<dyn AnyConsoleDevice>>,
    }

    impl Write for Printer<'_> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            if let Some(console) = self.selected {
                console.send(s.as_bytes());
            } else if self.devices.is_empty() {
                ostd::early_print!("{}", s);
            } else {
                for console in self.devices.values() {
                    console.send(s.as_bytes());
                }
            }
            Ok(())
        }
    }

    Printer {
        devices: &devices,
        selected: target.and_then(|name| devices.get(name)),
    }
    .write_fmt(args)
    .unwrap();
}

/// Copied from Rust std: <https://github.com/rust-lang/rust/blob/master/library/std/src/macros.rs>
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        $crate::_print(format_args!($($arg)*));
    }};
}

/// Copied from Rust std: <https://github.com/rust-lang/rust/blob/master/library/std/src/macros.rs>
#[macro_export]
macro_rules! println {
    () => {
        $crate::print!("\n")
    };
    ($($arg:tt)*) => {{
        $crate::_print(::core::format_args_nl!($($arg)*));
    }};
}
