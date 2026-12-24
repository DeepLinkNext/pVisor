// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match linux::run() {
        Ok(code) => code.into(),
        Err(err) => {
            eprintln!("linux-compat: {err:#}");
            2.into()
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("linux-compat needs a Linux reference kernel");
    std::process::exit(2);
}
