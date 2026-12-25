// SPDX-License-Identifier: MPL-2.0

//! A stock x86 Linux kernel with no host disks, shares or network devices.
use super::*;
use std::{ffi::CStr, io::Write, os::fd::AsRawFd};
use support::ok;

const START: &str = "LINUX_COMPAT_BEGIN";
const END: &str = "LINUX_COMPAT_END";

pub(super) fn boot(kernel: &Path, cpus: u8, filter: Option<&str>, cases: &[Case]) -> Result<Run> {
    let root = tempfile::tempdir()?;
    fs::copy(env::current_exe()?, root.path().join("init"))?;
    fs::write(root.path().join("selection"), filter.unwrap_or_default())?;
    let initrd = root.path().join("initrd");
    let mut archive = Command::new("cpio")
        .args(["--quiet", "-o", "-H", "newc", "--owner=0:0"])
        .current_dir(root.path())
        .stdin(Stdio::piped())
        .stdout(fs::File::create(&initrd)?)
        .spawn()?;
    archive
        .stdin
        .take()
        .unwrap()
        .write_all(b"init\nselection\n")?;
    ensure!(archive.wait()?.success(), "initramfs creation failed");
    let out = Command::new("timeout")
        .args([
            "--kill-after=3s",
            "45s",
            "qemu-system-x86_64",
            "-nodefaults",
            "-no-reboot",
            "-display",
            "none",
            "-serial",
            "stdio",
            "-enable-kvm",
            "-cpu",
            "host",
            "-smp",
            &cpus.to_string(),
            "-m",
            "512",
            "-nic",
            "none",
            "-kernel",
        ])
        .arg(kernel)
        .arg("-initrd")
        .arg(initrd)
        .args([
            "-append",
            "console=ttyS0 quiet panic=1 rdinit=/init -- reference-init",
        ])
        .stdin(Stdio::null())
        .output()?;
    let log = String::from_utf8_lossy(&out.stdout);
    let error = String::from_utf8_lossy(&out.stderr);
    ensure!(
        out.status.success(),
        "reference kernel {}: {error}\n{log}",
        out.status
    );
    let (_, body) = log
        .split_once(START)
        .with_context(|| format!("reference did not start: {error}\n{log}"))?;
    let (body, _) = body
        .split_once(END)
        .with_context(|| format!("incomplete reference run: {body}"))?;
    parse(Target::Linux, cases, body.trim().as_bytes())
}

pub(super) fn mount(path: &CStr, kind: &CStr, options: &CStr) -> Result<()> {
    fs::create_dir_all(path.to_str()?)?;
    // SAFETY: all arguments refer to terminated strings in the private initramfs.
    ok(unsafe {
        libc::mount(
            kind.as_ptr(),
            path.as_ptr(),
            kind.as_ptr(),
            0,
            options.as_ptr().cast(),
        )
    })
    .with_context(|| format!("mount {path:?}"))?;
    Ok(())
}

pub(super) fn init() -> Result<()> {
    ensure!(
        std::process::id() == 1
            && env::args().next().as_deref() == Some("/init")
            && Path::new("/selection").is_file(),
        "not the kit initramfs"
    );
    mount(c"/proc", c"proc", c"")?;
    ensure!(fs::read_to_string("/proc/cmdline")?.contains("rdinit=/init -- reference-init"));
    mount(c"/sys", c"sysfs", c"")?;
    mount(c"/sys/fs/cgroup", c"cgroup2", c"")?;
    mount(c"/dev", c"devtmpfs", c"")?;
    mount(c"/dev/pts", c"devpts", c"ptmxmode=0666")?;
    mount(c"/dev/shm", c"tmpfs", c"mode=1777")?;
    fs::hard_link("/init", "/probe")?;
    // SAFETY: SIOCSIFFLAGS uses the flags field of a zeroed Linux ifreq.
    unsafe {
        let socket = support::owned(libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0))?;
        let mut req: libc::ifreq = std::mem::zeroed();
        req.ifr_name[..2].copy_from_slice(&[b'l' as _, b'o' as _]);
        req.ifr_ifru.ifru_flags = libc::IFF_UP as _;
        ok(libc::ioctl(
            socket.as_raw_fd(),
            libc::SIOCSIFFLAGS as _,
            &req,
        ))?;
    }
    let selection = fs::read_to_string("/selection")?;
    let cases = Suite::select((!selection.is_empty()).then_some(selection.as_str()))?;
    println!("{START}");
    probe(Target::Linux, &cases, false, false)?;
    println!("{END}");
    io::stdout().flush()?;
    // SAFETY: only the isolated reference VM's PID 1 reaches here. QEMU exits on reset.
    unsafe {
        libc::reboot(libc::RB_AUTOBOOT);
    }
    Err(io::Error::last_os_error().into())
}
