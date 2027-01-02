//! Minimal PID 1: initialize the guest, supervise its workload, and report exit.
use pvisor_init::api::GuestValidation;
use pvisor_init::api::{
    CONFIG_PATH, DEFERRED_ROOT_ENV, DEFERRED_ROOT_MOUNTPOINT, DEFERRED_ROOT_TAG, GuestConfig,
    NetworkConfig,
};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod control;
mod files;
mod process;
mod reclaim;
mod root_disk;
mod shares;
mod startup_profile;

// No Rust std I/O, allocation, panicking or threads are allowed here: this is
// called from a libc constructor before std::rt::init. Only PID 1 owns guest
// mounts; executing this binary on the host must have no bootstrap side effects.
#[cfg(not(test))]
pub(super) extern "C" fn bootstrap_stdio() {
    if unsafe { libc::getpid() } != 1 {
        return;
    }
    unsafe { repair_standard_fds() };
}

/// Supply only missing standard descriptors. Existing console descriptors keep
/// their identity and flags. Called before threads exist; failure is left to
/// the Rust runtime's fail-closed standard-descriptor check.
unsafe fn repair_standard_fds() {
    let missing = std::array::from_fn::<_, 3, _>(|fd| {
        (unsafe { libc::fcntl(fd as i32, libc::F_GETFD) }) < 0
            && unsafe { *libc::__errno_location() } == libc::EBADF
    });
    if !missing.iter().any(|missing| *missing) {
        return;
    }
    let mut null = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if null < 0 {
        // Minimal images need not contain /dev. The kernel's automatic
        // devtmpfs mount then fails before it reaches PID 1. Mount it here;
        // initialize() also accepts EBUSY when it gets to the same mount.
        unsafe {
            libc::mkdir(c"/dev".as_ptr(), 0o755);
            libc::mount(
                c"devtmpfs".as_ptr(),
                c"/dev".as_ptr(),
                c"devtmpfs".as_ptr(),
                libc::MS_RELATIME,
                std::ptr::null(),
            );
            null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC);
        }
    }
    if null < 0 {
        return;
    }
    for (fd, missing) in missing.into_iter().enumerate() {
        if missing {
            // open() may itself have filled this slot. Clear CLOEXEC in that
            // case too: it must remain a standard stream across exec.
            if null == fd as i32 {
                unsafe { libc::fcntl(null, libc::F_SETFD, 0) };
            } else {
                unsafe { libc::dup2(null, fd as i32) };
            }
        }
    }
    if null > 2 {
        unsafe { libc::close(null) };
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn mount(source: &str, target: &Path, kind: &str, flags: libc::c_ulong) -> io::Result<()> {
    mount_once(source, target, kind, flags, None)
}

fn mount_once(
    source: &str,
    target: &Path,
    kind: &str,
    flags: libc::c_ulong,
    options: Option<&str>,
) -> io::Result<()> {
    match mount_with_options(source, target, kind, flags, options) {
        Err(error) if error.raw_os_error() == Some(libc::EBUSY) => Ok(()),
        result => result,
    }
}

fn mount_with_options(
    source: &str,
    target: &Path,
    kind: &str,
    flags: libc::c_ulong,
    options: Option<&str>,
) -> io::Result<()> {
    let source = CString::new(source)?;
    let target = CString::new(target.as_os_str().as_encoded_bytes())?;
    let kind = CString::new(kind)?;
    let options = options.map(CString::new).transpose()?;
    let result = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            kind.as_ptr(),
            flags,
            options
                .as_ref()
                .map_or(std::ptr::null(), |options| options.as_ptr().cast()),
        )
    };
    check(result)
}

fn named_stdio_ports(directory: &Path) -> io::Result<[Option<PathBuf>; 3]> {
    let mut ports = [None, None, None];
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(ports),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = match fs::read_to_string(entry.path().join("name")) {
            Ok(name) => name,
            // The console's unnamed port has no name attribute. Named ports
            // also lack it until the host's PORT_NAME message is processed.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let fd = match name.trim() {
            "krun-stdin" => 0,
            "krun-stdout" => 1,
            "krun-stderr" => 2,
            _ => continue,
        };
        ports[fd] = Some(Path::new("/dev").join(entry.file_name()));
    }
    Ok(ports)
}

fn wait_stdio_ports(
    directory: &Path,
    required: Option<[bool; 3]>,
    timeout: Duration,
) -> io::Result<[Option<PathBuf>; 3]> {
    let deadline = Instant::now() + timeout;
    loop {
        let ports = named_stdio_ports(directory)?;
        if required.is_none_or(|required| {
            required
                .iter()
                .zip(&ports)
                .all(|(needed, port)| !needed || port.is_some())
        }) {
            return Ok(ports);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "required virtio console ports did not become ready",
            ));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn ensure_device_alias(path: &Path, target: &str) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::os::unix::fs::symlink(target, path)
        }
        Err(error) => Err(error),
        Ok(metadata)
            if metadata.file_type().is_symlink() && fs::read_link(path)? == Path::new(target) =>
        {
            Ok(())
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("guest device alias collision: {}", path.display()),
        )),
    }
}

fn ensure_standard_stream_links(dev: &Path) -> io::Result<()> {
    // devtmpfs supplies device nodes, not these userspace aliases. Resolve
    // /proc/self in the workload that opens the alias, never pin PID 1's FDs.
    for (name, target) in [
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ] {
        ensure_device_alias(&dev.join(name), target)?;
    }
    Ok(())
}

fn proc_options(config: &GuestConfig) -> Option<&'static str> {
    const CAP_SYS_PTRACE: u32 = 19;
    let caps = config.process.as_ref()?.capabilities.as_ref()?;
    // PID 1 and kernel threads share the guest PID namespace, not the workload's privileges.
    (!caps.contains(&CAP_SYS_PTRACE)).then_some("hidepid=4")
}

fn initialize_filesystems(config: &GuestConfig) -> io::Result<()> {
    let restricted = libc::MS_NODEV | libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_RELATIME;
    for (source, target, kind, flags) in [
        ("devtmpfs", "/dev", "devtmpfs", libc::MS_RELATIME),
        ("proc", "/proc", "proc", restricted),
        ("sysfs", "/sys", "sysfs", restricted),
        ("cgroup2", "/sys/fs/cgroup", "cgroup2", restricted),
        (
            "devpts",
            "/dev/pts",
            "devpts",
            libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_RELATIME,
        ),
        (
            "tmpfs",
            "/dev/shm",
            "tmpfs",
            libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_RELATIME,
        ),
    ] {
        fs::create_dir_all(target)?;
        let options = match kind {
            "proc" => proc_options(config),
            // A symlink-based /dev/ptmx needs an accessible multiplexor inside devpts.
            "devpts" if Path::new("/dev/ptmx").is_symlink() => Some("ptmxmode=0666"),
            _ => None,
        };
        mount_once(source, Path::new(target), kind, flags, options)?;
    }
    ensure_standard_stream_links(Path::new("/dev"))?;
    let hostname = ensure_local_hostname(config.hostname.as_deref())?;
    ensure_etc_hosts_at(Path::new("/etc/hosts"), &hostname)?;
    Ok(())
}

fn initialize(config: &GuestConfig) -> io::Result<()> {
    initialize_filesystems(config)?;
    if config.unprivileged_ports {
        // Only guest PID 1 reaches here, before any workload shares are installed.
        fs::write("/proc/sys/net/ipv4/ip_unprivileged_port_start", b"0\n")?;
    }
    if let Some(enabled) = config.ipv4_src_valid_mark {
        fs::write(
            "/proc/sys/net/ipv4/conf/all/src_valid_mark",
            if enabled { b"1\n" } else { b"0\n" },
        )?;
    }
    // PID 1 can already be a session leader, in which case setsid returns EPERM.
    if unsafe { libc::setsid() } < 0
        && io::Error::last_os_error().raw_os_error() != Some(libc::EPERM)
    {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        libc::ioctl(0, libc::TIOCSCTTY, 1);
    }
    let ports = wait_stdio_ports(
        Path::new("/sys/class/virtio-ports"),
        config.stdio_ports,
        Duration::from_secs(5),
    )?;
    for (fd, port) in ports.iter().enumerate() {
        if let Some(port) = port {
            redirect(fd as libc::c_int, port)?;
        }
    }
    // Interactive streams use the canonical tty; captured ports remain separate.
    for fd in 0..3 {
        if unsafe { libc::isatty(fd) } == 1 {
            redirect(fd, Path::new("/dev/hvc0"))?;
        }
    }
    let socket = network_socket()?;
    interface_up(socket.as_raw_fd(), "lo")?;
    Ok(())
}

fn default_hostname_needed(hostname: &[u8]) -> bool {
    hostname.is_empty() || hostname == b"(none)"
}

fn hostname_for_boot(boot_id: &str) -> io::Result<String> {
    let id = boot_id.trim();
    if id.len() != 36
        || !id.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid guest boot ID",
        ));
    }
    let suffix: String = id.chars().filter(|byte| *byte != '-').take(12).collect();
    Ok(format!("pvisor-{suffix}"))
}

fn ensure_local_hostname(requested: Option<&str>) -> io::Result<String> {
    // Never change the caller's host UTS namespace from an ordinary process.
    if unsafe { libc::getpid() } != 1 {
        return Err(io::Error::other(
            "hostname initialization requires guest PID 1",
        ));
    }
    let mut bytes = [0_u8; 256];
    check(unsafe { libc::gethostname(bytes.as_mut_ptr().cast(), bytes.len()) })?;
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    if requested.is_some() || default_hostname_needed(&bytes[..end]) {
        // Linux's unset "(none)" is not a DNS hostname. libc name lookups can
        // retry FORMERR replies for seconds while HTTPServer binds its socket.
        // Do not use the reserved loopback name: MariaDB's bootstrap removes
        // root@hostname before setting the password for root@localhost.
        let hostname = match requested {
            Some(name) => name.to_owned(),
            None => hostname_for_boot(&fs::read_to_string("/proc/sys/kernel/random/boot_id")?)?,
        };
        check(unsafe { libc::sethostname(hostname.as_ptr().cast(), hostname.len()) })?;
        return Ok(hostname);
    }
    Ok(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

/// Container images may omit `/etc/hosts` or leave a zero-byte mount point.
/// Supply loopback entries before the workload starts, even without networking.
fn ensure_etc_hosts_at(path: &Path, hostname: &str) -> io::Result<bool> {
    const DEFAULT_HOSTS: &str = "# Generated by pvisor-init; local boot identity.\n127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n";
    let valid_alias = |name: &str| {
        name != "localhost"
            && name.len() <= 253
            && name.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label.as_bytes()[0].is_ascii_alphanumeric()
                    && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
    };
    let populated = match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => return Ok(false),
        Ok(meta) => meta.len() != 0,
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(err) => return Err(err),
    };
    if populated {
        // Cold boots retain the upper. Refresh only our exact template.
        let owned = fs::read_to_string(path).ok().is_some_and(|text| {
            text.strip_prefix(DEFAULT_HOSTS).is_some_and(|tail| {
                tail.is_empty()
                    || tail
                        .strip_prefix("127.0.0.1\t")
                        .and_then(|tail| tail.strip_suffix('\n'))
                        .is_some_and(valid_alias)
            })
        });
        if !owned {
            return Ok(false);
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut hosts = DEFAULT_HOSTS.to_owned();
    // A preexisting kernel hostname is preserved, but only DNS-safe labels may
    // be inserted into a generated hosts file.
    if valid_alias(hostname) {
        hosts.push_str(&format!("127.0.0.1\t{hostname}\n"));
    }
    fs::write(path, hosts)?;
    Ok(true)
}

fn redirect(fd: libc::c_int, path: &Path) -> io::Result<()> {
    let file = OpenOptions::new().read(fd == 0).write(fd != 0).open(path)?;
    check(unsafe { libc::dup2(file.as_raw_fd(), fd) })
}

fn network_socket() -> io::Result<File> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    check(fd)?;
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn interface(name: &str) -> libc::ifreq {
    let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
    for (dest, source) in request.ifr_name.iter_mut().zip(name.bytes()) {
        *dest = source as libc::c_char;
    }
    request
}

fn interface_up(fd: libc::c_int, name: &str) -> io::Result<()> {
    let mut request = interface(name);
    check(unsafe { libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut request) })?;
    unsafe {
        if request.ifr_ifru.ifru_flags & libc::IFF_UP as libc::c_short != 0 {
            return Ok(());
        }
        request.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
    }
    check(unsafe { libc::ioctl(fd, libc::SIOCSIFFLAGS as _, &request) })
}

fn address(ip: [u8; 4]) -> libc::sockaddr {
    let address = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes(ip),
        },
        sin_zero: [0; 8],
    };
    // sockaddr and sockaddr_in have identical sizes on the supported Linux targets.
    unsafe { std::mem::transmute(address) }
}

fn configure_network(config: &NetworkConfig) -> io::Result<()> {
    let socket = network_socket()?;
    let fd = socket.as_raw_fd();
    let mut request = interface("eth0");
    request.ifr_ifru.ifru_addr = address(config.address);
    check(unsafe { libc::ioctl(fd, libc::SIOCSIFADDR as _, &request) })?;
    request.ifr_ifru.ifru_netmask = address([255, 255, 255, 0]);
    check(unsafe { libc::ioctl(fd, libc::SIOCSIFNETMASK as _, &request) })?;
    interface_up(fd, "eth0")?;
    let mut route: libc::rtentry = unsafe { std::mem::zeroed() };
    route.rt_dst = address([0; 4]);
    route.rt_genmask = address([0; 4]);
    route.rt_gateway = address(config.gateway);
    route.rt_flags = libc::RTF_UP | libc::RTF_GATEWAY;
    check(unsafe { libc::ioctl(fd, libc::SIOCADDRT as _, &route) })
}

fn resource(name: &str) -> io::Result<libc::c_int> {
    let value = match name {
        "RLIMIT_AS" => libc::RLIMIT_AS,
        "RLIMIT_CORE" => libc::RLIMIT_CORE,
        "RLIMIT_CPU" => libc::RLIMIT_CPU,
        "RLIMIT_DATA" => libc::RLIMIT_DATA,
        "RLIMIT_FSIZE" => libc::RLIMIT_FSIZE,
        "RLIMIT_MEMLOCK" => libc::RLIMIT_MEMLOCK,
        "RLIMIT_NOFILE" => libc::RLIMIT_NOFILE,
        "RLIMIT_NPROC" => libc::RLIMIT_NPROC,
        "RLIMIT_RSS" => libc::RLIMIT_RSS,
        "RLIMIT_STACK" => libc::RLIMIT_STACK,
        "RLIMIT_LOCKS" => libc::RLIMIT_LOCKS,
        "RLIMIT_SIGPENDING" => libc::RLIMIT_SIGPENDING,
        "RLIMIT_MSGQUEUE" => libc::RLIMIT_MSGQUEUE,
        "RLIMIT_NICE" => libc::RLIMIT_NICE,
        "RLIMIT_RTPRIO" => libc::RLIMIT_RTPRIO,
        "RLIMIT_RTTIME" => libc::RLIMIT_RTTIME,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported limit {name}"),
            ));
        }
    };
    Ok(value as libc::c_int)
}

struct AttachedInput {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<io::Result<()>>>,
}

impl AttachedInput {
    fn start(fd: i32, mut input: impl Write + Send + 'static) -> Self {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let worker = std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while !cancelled.load(Ordering::Acquire) {
                let mut poll = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ready = unsafe { libc::poll(&mut poll, 1, 25) };
                if ready < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                if ready == 0 {
                    continue;
                }
                let count = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
                if count == 0 {
                    return Ok(());
                }
                if count < 0 {
                    let error = io::Error::last_os_error();
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) {
                        continue;
                    }
                    return Err(error);
                }
                let mut pending = &buffer[..count as usize];
                while !pending.is_empty() && !cancelled.load(Ordering::Acquire) {
                    match input.write(pending) {
                        Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                        Ok(size) => pending = &pending[size..],
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Err(error)
                            if error.kind() == io::ErrorKind::BrokenPipe
                                || error.raw_os_error() == Some(libc::EIO) =>
                        {
                            return Ok(());
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            Ok(())
        });
        Self {
            stop,
            worker: Some(worker),
        }
    }

    fn finish(&mut self) -> io::Result<()> {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.worker.take().map_or(Ok(()), |worker| {
            worker
                .join()
                .map_err(|_| io::Error::other("attached input pump panicked"))?
        })
    }
}

impl Drop for AttachedInput {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn workload(config: &GuestConfig, signals: Option<File>) -> io::Result<i32> {
    let mut startup = startup_profile::Span::start("guest.spawn", startup_profile_enabled(config));
    let processes = process::Processes::default();
    let listener = config.control.then(control::listener).transpose()?;
    // Open and mask host-only serial devices before the first untrusted process.
    let serial = config
        .serial_control
        .then(control::serial_ports)
        .transpose()?;
    let process::Spawned {
        process,
        input,
        outputs,
    } = match processes.spawn(config, false) {
        Ok(spawned) => spawned,
        Err(error) => {
            let Some(code) = process::spawn_error(&error) else {
                return Err(error);
            };
            let _ = writeln!(io::stderr(), "{}", process::exec_diagnostic(config, &error));
            return Ok(code);
        }
    };
    startup.complete();
    drop(startup);
    let pumps: Vec<_> = outputs
        .into_iter()
        .map(|(mut reader, fd)| {
            std::thread::spawn(move || {
                let mut buffer = [0; 16384];
                loop {
                    let size = process::read_chunk(&mut reader, &mut buffer)?;
                    if size == 0 {
                        return Ok::<_, io::Error>(());
                    }
                    if fd == 2 {
                        io::stderr().write_all(&buffer[..size])?;
                        io::stderr().flush()?;
                    } else {
                        io::stdout().write_all(&buffer[..size])?;
                        io::stdout().flush()?;
                    }
                }
            })
        })
        .collect();
    let mut attached_input = None;
    if let Some(port) = signals {
        let registry = processes.clone();
        let (pid, generation) = (process.id(), process.generation());
        if let Err(error) = std::thread::Builder::new()
            .name("workload-signal".into())
            .spawn(move || {
                if let Err(error) = control::workload_loop(port, registry, pid, generation) {
                    eprintln!("workload signal channel closed: {error}");
                }
            })
        {
            let _ = processes.signal(pid, libc::SIGKILL);
            let _ = processes.supervise(process);
            return Err(error);
        }
    }
    if let Some(listener) = listener {
        control::start(
            listener,
            config.clone(),
            processes.clone(),
            process.id(),
            input,
        );
    } else if let Some(ports) = serial {
        if let Err(error) = control::start_serial(
            ports,
            config.clone(),
            processes.clone(),
            process.id(),
            input,
        ) {
            let _ = processes.signal(process.id(), libc::SIGKILL);
            let _ = processes.supervise(process);
            return Err(error);
        }
    } else if config
        .process
        .as_ref()
        .is_some_and(|options| options.attached)
        && let Some(input) = input
    {
        attached_input = Some(AttachedInput::start(libc::STDIN_FILENO, input));
    }
    let code = processes.supervise(process);
    let input_result = attached_input
        .as_mut()
        .map(AttachedInput::finish)
        .transpose();
    let mut output_result = Ok(());
    for pump in pumps {
        let result = pump
            .join()
            .map_err(|_| io::Error::other("output pump panicked"))
            .and_then(|result| result);
        if output_result.is_ok() {
            output_result = result;
        }
    }
    input_result?;
    output_result?;
    code
}

fn startup_profile_enabled(config: &GuestConfig) -> bool {
    config
        .env
        .get("PVISOR_STARTUP_PROFILE")
        .is_some_and(|value| value == "1")
}

fn enter_wal_root(wal_root: &mut Option<File>) -> io::Result<()> {
    mount(
        "pvisor-root-lower",
        Path::new("/lower"),
        "virtiofs",
        libc::MS_RDONLY,
    )?;
    mount("pvisor-wal-stage", Path::new("/wal"), "virtiofs", 0)?;
    wal_root.insert(File::open("/wal")?).sync_all()?;
    // The private host upper can have different native permissions from the image.
    use std::os::unix::fs::{MetadataExt, fchown};
    let lower = fs::metadata("/lower")?;
    let upper = File::open("/wal/upper")?;
    let backing = upper.metadata()?;
    if (backing.uid(), backing.gid()) != (lower.uid(), lower.gid()) {
        fchown(&upper, Some(lower.uid()), Some(lower.gid()))?;
    }
    if upper.metadata()?.mode() != lower.mode() {
        upper.set_permissions(lower.permissions())?;
    }
    mount_with_options(
        "overlay",
        Path::new("/merged"),
        "overlay",
        0,
        Some("lowerdir=/lower,upperdir=/wal/upper,workdir=/wal/work,userxattr"),
    )?;
    check(unsafe { libc::chroot(c"/merged".as_ptr()) })?;
    std::env::set_current_dir("/")
}

fn enter_deferred_root() -> io::Result<()> {
    let target = Path::new(DEFERRED_ROOT_MOUNTPOINT);
    mount_with_options(
        DEFERRED_ROOT_TAG,
        target,
        "virtiofs",
        libc::MS_RELATIME,
        None,
    )?;
    let target = CString::new(DEFERRED_ROOT_MOUNTPOINT)?;
    check(unsafe { libc::chroot(target.as_ptr()) })?;
    std::env::set_current_dir("/")
}

fn run(wal_root: &mut Option<File>) -> io::Result<i32> {
    // The opt-in bit lives in the virtual config, unavailable until it is read.
    // This one entry timestamp also accounts for config I/O when profiling is on.
    let entry = Instant::now();
    let mut bytes = Vec::new();
    File::open(CONFIG_PATH)?
        .take(1_048_577)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 1_048_576 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "guest config exceeds 1 MiB",
        ));
    }
    let config: GuestConfig = serde_json::from_slice(&bytes)?;
    let profiling = startup_profile_enabled(&config);
    let mut config_span = startup_profile::Span::since("guest.config", profiling.then_some(entry));
    config.validate()?; // Validate before any configuration side effects.
    if std::env::var("PVISOR_ROOT_WAL").as_deref() == Ok("1") {
        enter_wal_root(wal_root)?;
    }
    config_span.complete();
    let mut startup = startup_profile::Span::start("guest.initialize", profiling);
    initialize(&config)?;
    if let Some(root) = &config.root_disk {
        root_disk::enter(root, config.network.as_ref())?;
        initialize_filesystems(&config)?;
    }
    startup.complete();
    // Config I/O ends before initialization, but emit only after stderr is ready.
    drop(config_span);
    drop(startup);
    let mut startup = startup_profile::Span::start("guest.mounts_network", profiling);
    if let Some(scratch) = &config.temporary_filesystem {
        // Never cover image contents or an existing guest mount. Only this
        // newly created directory may become the private scratch filesystem.
        fs::create_dir(&scratch.path)?;
        mount_with_options(
            "tmpfs",
            &scratch.path,
            "tmpfs",
            libc::MS_NODEV | libc::MS_NOSUID | libc::MS_RELATIME,
            Some(&format!("size={},mode=1777", scratch.size_bytes)),
        )?;
    }
    if let Some(target) = &config.workspace
        && !config
            .mounts
            .iter()
            .any(|m| m.tag == pvisor_init::api::WRITABLE_STAGE_TAG && m.target == *target)
    {
        mount("pvisor-workspace", target, "virtiofs", 0)?;
    }
    if let Some(target) = &config.payloads_dir {
        // Read-only shared payloads: the device enforces immutability, the
        // mount adds `ro,dax=inode` so guest reads map the host copy
        // directly instead of duplicating it into guest page cache. A
        // failed mount is fatal — staged symlinks would dangle.
        fs::create_dir_all(target)?;
        mount_with_options(
            "pvisor-payloads",
            target,
            "virtiofs",
            libc::MS_RDONLY,
            Some("dax=inode"),
        )?;
    }
    for share in &config.shares {
        // Pod volume mounts the VM tier re-expresses as shares. Read-only
        // datasets are host-enforced read-only passthrough: the host may
        // keep updating them (ConfigMap rotation) and the guest sees those
        // updates, unlike the physically immutable payloads share above. A
        // failed mount is fatal — the workload expects the volume to exist.
        fs::create_dir_all(&share.path)?;
        if share.read_only {
            mount_with_options(&share.tag, &share.path, "virtiofs", libc::MS_RDONLY, None)?;
        } else {
            mount(&share.tag, &share.path, "virtiofs", 0)?;
        }
    }
    if let Some(network) = &config.network {
        configure_network(network)?;
    }
    startup.complete();
    drop(startup);
    let mut startup = startup_profile::Span::start("guest.helpers", profiling);
    let signals = config
        .workload_signals
        .then(control::workload_port)
        .transpose()?;
    // Finish the workspace mount before starting helpers that may access it.
    shares::install(&config, wal_root)?;
    if config
        .mounts
        .iter()
        .any(|m| m.tag == pvisor_init::api::WRITABLE_STAGE_TAG)
    {
        std::os::unix::fs::symlink("/proc/1/exe", "/dev/pvisor-save")?;
    }
    if let Some(argv) = &config.agent {
        let program = argv
            .first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty agent argv"))?;
        Command::new(program)
            .args(&argv[1..])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
    }
    for (sidecar_index, sidecar) in config.sidecars.iter().enumerate() {
        // Advisory daemons: a spawn or log failure is reported on the
        // console and never aborts the workload. stderr (and stdout) append
        // to the sidecar's log inside the guest root; the workload's task
        // IO is never shared.
        match crate::command::sidecar(&config, sidecar_index) {
            Ok(mut command) => {
                let null = || (Stdio::null(), Stdio::null());
                let stdio = match OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&sidecar.log)
                {
                    Ok(log) => match log.try_clone() {
                        Ok(copy) => (Stdio::from(log), Stdio::from(copy)),
                        Err(error) => {
                            eprintln!(
                                "pvisor guest: sidecar log {}: {error}",
                                sidecar.log.display()
                            );
                            null()
                        }
                    },
                    Err(error) => {
                        eprintln!(
                            "pvisor guest: sidecar log {}: {error}",
                            sidecar.log.display()
                        );
                        null()
                    }
                };
                // Overlay payload env on workload env, then apply the workload's Docker-style HOME default.
                if !config.env.contains_key("HOME") && !sidecar.env.contains_key("HOME") {
                    command.env(
                        "HOME",
                        process::default_home(
                            0,
                            &fs::read_to_string("/etc/passwd").unwrap_or_default(),
                        ),
                    );
                }
                if let Err(error) = command
                    .stdin(Stdio::null())
                    .stdout(stdio.0)
                    .stderr(stdio.1)
                    .spawn()
                {
                    eprintln!(
                        "pvisor guest: sidecar {:?} failed to start: {error}",
                        sidecar.argv.first()
                    );
                }
            }
            Err(error) => eprintln!("pvisor guest: invalid sidecar: {error}"),
        }
    }
    for bridge in &config.bridges {
        // Advisory relays: failures report on the console and never affect
        // the workload (the host executor's probes surface the outage).
        match vsock_listen(bridge.vsock_port) {
            Ok(listener) => {
                let tcp_port = bridge.tcp_port;
                let vsock_port = bridge.vsock_port;
                std::thread::spawn(move || run_port_bridge(listener, tcp_port, vsock_port));
            }
            Err(error) => eprintln!(
                "pvisor guest: bridge vsock {} listener failed: {error}",
                bridge.vsock_port
            ),
        }
    }
    startup.complete();
    drop(startup);
    workload(&config, signals)
}

/// How long one bridged connection waits for its guest service to start
/// listening after the host side connects.
const BRIDGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

fn write_bridge_ready(fd: std::os::fd::RawFd) -> io::Result<()> {
    let byte = [pvisor_init::api::BRIDGE_READY_BYTE];
    loop {
        let written = unsafe { libc::write(fd, byte.as_ptr().cast(), 1) };
        if written == 1 {
            return Ok(());
        }
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "bridge readiness byte was not written",
            ));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Retry a guest loopback connect while an injected or in-guest service is
/// still starting, bounded so a dead target fails promptly.
fn retry_bridge_connect<T>(
    mut connect: impl FnMut() -> io::Result<T>,
    timeout: Duration,
) -> io::Result<T> {
    let deadline = Instant::now() + timeout;
    let mut delay = Duration::from_millis(10);
    loop {
        match connect() {
            Ok(connected) => return Ok(connected),
            Err(error) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(error);
                }
                std::thread::sleep(std::cmp::min(delay, deadline - now));
                delay = std::cmp::min(delay * 2, Duration::from_millis(100));
            }
        }
    }
}

/// Accept loop of one port bridge: every AF_VSOCK connection is pumped to
/// guest 127.0.0.1:tcp_port and back. One guest TCP connection per vsock
/// connection; both directions share it.
fn run_port_bridge(listener: std::os::fd::OwnedFd, tcp_port: u16, vsock_port: u32) {
    loop {
        let client = unsafe {
            libc::accept4(
                listener.as_raw_fd(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        if client < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            eprintln!("pvisor guest: bridge vsock {vsock_port} accept: {error}");
            return;
        }
        let client = unsafe { std::os::fd::OwnedFd::from_raw_fd(client) };
        std::thread::spawn(move || {
            let service = match retry_bridge_connect(
                || std::net::TcpStream::connect(("127.0.0.1", tcp_port)),
                BRIDGE_CONNECT_TIMEOUT,
            ) {
                Ok(service) => service,
                Err(error) => {
                    eprintln!(
                        "pvisor guest: bridge vsock {vsock_port} to 127.0.0.1:{tcp_port}: {error}"
                    );
                    return;
                }
            };
            if let Err(error) = write_bridge_ready(client.as_raw_fd()) {
                eprintln!("pvisor guest: bridge vsock {vsock_port} readiness handshake: {error}");
                return;
            }
            let _ = pump_vsock_to_tcp(client, service);
        });
    }
}

/// Byte pump for one bridged connection: vsock ↔ guest TCP.
fn pump_vsock_to_tcp(vsock: std::os::fd::OwnedFd, service: std::net::TcpStream) -> io::Result<()> {
    let mut vsock_read = unsafe { File::from_raw_fd(libc::dup(vsock.as_raw_fd())) };
    let mut vsock_write = unsafe { File::from_raw_fd(libc::dup(vsock.as_raw_fd())) };
    drop(vsock);
    let mut service = service;
    let mut service_write = service.try_clone()?;
    let up = std::thread::spawn(move || {
        let _ = io::copy(&mut vsock_read, &mut service_write);
        let _ = service_write.shutdown(std::net::Shutdown::Write);
    });
    let _ = io::copy(&mut service, &mut vsock_write);
    let _ = up.join();
    Ok(())
}

/// Listen on a guest AF_VSOCK port (host connections arrive through the
/// executor's vsock tunnel). AF_VSOCK has no std API; the raw syscall shape
/// matches AF_UNIX.
fn vsock_listen(port: u32) -> io::Result<std::os::fd::OwnedFd> {
    let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    check(fd)?;
    let mut address: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    address.svm_family = libc::AF_VSOCK as u16;
    // VMADDR_CID_ANY (-1): any context may connect.
    address.svm_cid = u32::MAX;
    address.svm_port = port;
    let bound = unsafe {
        libc::bind(
            fd,
            (&mut address as *mut libc::sockaddr_vm).cast(),
            std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
        )
    };
    if bound != 0 {
        let error = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(error);
    }
    if unsafe { libc::listen(fd, 16) } != 0 {
        let error = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(error);
    }
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

pub fn main() {
    if unsafe { libc::getpid() } != 1 {
        if std::env::args_os()
            .next()
            .as_deref()
            .and_then(|p| Path::new(p).file_name())
            == Some("pvisor-save".as_ref())
        {
            let args: Vec<_> = std::env::args_os().skip(1).collect();
            if let [name] = args.as_slice()
                && let Some(name) = name.to_str()
            {
                match control::save(name) {
                    Ok(()) => return,
                    Err(error) => eprintln!("pvisor-save: {error}"),
                }
            } else {
                eprintln!("usage: /dev/pvisor-save NAME");
            }
            std::process::exit(1);
        }
        eprintln!("pvisor-init must run as PID 1");
        std::process::exit(125);
    }
    let root = File::open("/").expect("open root to report guest exit");
    let token = (|| -> io::Result<_> {
        check(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) })?;
        let mut token = [0u8; pvisor_init::api::EXIT_TOKEN_BYTES];
        check(unsafe {
            libc::ioctl(
                root.as_raw_fd(),
                pvisor_init::api::EXIT_CLAIM_IOCTL as _,
                token.as_mut_ptr(),
            )
        })?;
        Ok(token)
    })();
    let mut wal_root = None;
    let mut code = match token
        .as_ref()
        .map_err(|error| io::Error::other(error.to_string()))
        .and_then(|_| {
            if std::env::var(DEFERRED_ROOT_ENV).as_deref() == Ok("1") {
                enter_deferred_root()?;
            }
            run(&mut wal_root)
        }) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("pvisor guest: {error}");
            // Keep an early initialization error visible in an owned rootfs
            // even when console ports have not been configured yet.
            let _ = fs::write("/.pvisor-guest-error", error.to_string());
            125
        }
    };
    // A failed workspace barrier is not an authenticated workload exit, even
    // when an earlier barrier already published a valid revision.
    let workspace_wal = std::env::var("PVISOR_STAGE_WAL").as_deref() == Ok("1");
    let mut synced = !workspace_wal || wal_root.is_some();
    if let Err(error) = sync_writeback_mounts(wal_root.is_some()) {
        eprintln!("guest writeback failed: {error}");
        code = 125;
        synced = false;
    }
    unsafe { libc::sync() };
    if let Some(wal_root) = wal_root
        && let Err(error) = wal_root.sync_all()
    {
        eprintln!("root stage writeback failed: {error}");
        code = 125;
        synced = false;
    }
    if let Ok(token) = token
        && (!workspace_wal || synced)
    {
        let report = pvisor_init::api::GuestExitReport::report(&token, code).and_then(|bytes| {
            check(unsafe {
                libc::ioctl(
                    root.as_raw_fd(),
                    pvisor_init::api::EXIT_REPORT_IOCTL as _,
                    bytes.as_ptr(),
                )
            })
        });
        if let Err(error) = report {
            eprintln!("report guest exit: {error}");
        }
    }
    unsafe {
        libc::reboot(libc::RB_AUTOBOOT);
    }
    // A failed reboot must not let PID 1 exit and leave an unexplained kernel panic.
    eprintln!("guest reboot failed: {}", io::Error::last_os_error());
    loop {
        unsafe {
            libc::pause();
        }
    }
}

fn sync_mount(wal: bool, mut sync: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    match sync() {
        // The WAL keeps a timed-out barrier pinned until its reply is consumed.
        Err(error) if wal && error.raw_os_error() == Some(libc::ETIMEDOUT) => sync(),
        result => result,
    }
}

fn sync_writeback_mounts(wal: bool) -> io::Result<()> {
    let mut mounts = Vec::new();
    File::open("/proc/self/mounts")?
        .take((1 << 20) + 1)
        .read_to_end(&mut mounts)?;
    let mut failed = None;
    for path in crate::mounts::writeback_mounts(&mounts)? {
        let result = File::open(&path).and_then(|file| {
            sync_mount(wal && path == Path::new("/"), || {
                check(unsafe { libc::syncfs(file.as_raw_fd()) })
            })
        });
        if let Err(error) = result {
            failed.get_or_insert_with(|| io::Error::other(format!("{}: {error}", path.display())));
        }
    }
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::bootstrap(None, None)]
    #[case::unbounded(Some(None), None)]
    #[case::ptrace_retained(Some(Some(vec![0, 19])), None)]
    #[case::bounded(Some(Some(vec![0, 1, 3])), Some("hidepid=4"))]
    #[case::empty_set(Some(Some(vec![])), Some("hidepid=4"))]
    fn procfs_visibility_follows_process_bounds(
        #[case] bounds: Option<Option<Vec<u32>>>,
        #[case] expected: Option<&str>,
    ) {
        let config = GuestConfig {
            process: bounds.map(|capabilities| pvisor_init::api::ProcessConfig {
                capabilities,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(proc_options(&config), expected);
    }

    #[rstest::rstest]
    #[case::late_ack(true, libc::ETIMEDOUT, 0, 2, 0)]
    #[case::stalled(true, libc::ETIMEDOUT, libc::ETIMEDOUT, 2, libc::ETIMEDOUT)]
    #[case::late_error(true, libc::ETIMEDOUT, libc::EIO, 2, libc::EIO)]
    #[case::write_error(true, libc::EIO, 0, 1, libc::EIO)]
    #[case::other_mount(false, libc::ETIMEDOUT, 0, 1, libc::ETIMEDOUT)]
    fn wal_final_barrier(
        #[case] wal: bool,
        #[case] first: i32,
        #[case] second: i32,
        #[case] expected_calls: usize,
        #[case] expected_errno: i32,
    ) {
        let mut calls = 0;
        let result = sync_mount(wal, || {
            let errno = [first, second][calls];
            calls += 1;
            match errno {
                0 => Ok(()),
                _ => Err(io::Error::from_raw_os_error(errno)),
            }
        });
        assert_eq!(calls, expected_calls);
        assert_eq!(
            result.err().and_then(|e| e.raw_os_error()).unwrap_or(0),
            expected_errno
        );
    }

    #[test]
    fn bridge_connect_retries_until_the_guest_service_listens() {
        let attempts = std::cell::Cell::new(0u32);
        let value = retry_bridge_connect(
            || {
                let next = attempts.get() + 1;
                attempts.set(next);
                if next < 3 {
                    Err(io::Error::new(
                        io::ErrorKind::ConnectionRefused,
                        "service not listening yet",
                    ))
                } else {
                    Ok(next)
                }
            },
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(value, 3);
        assert_eq!(attempts.get(), 3);

        let mut calls = 0u32;
        let error = retry_bridge_connect(
            || {
                calls += 1;
                Err::<(), _>(io::Error::new(io::ErrorKind::ConnectionRefused, "closed"))
            },
            Duration::from_millis(20),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
        assert!(calls >= 2, "bounded retry attempted {calls} times");
    }

    #[test]
    fn bridge_ready_byte_marks_a_connected_guest_listener() {
        let (mut near, far) = std::os::unix::net::UnixStream::pair().unwrap();
        write_bridge_ready(far.as_raw_fd()).unwrap();
        let mut byte = [0u8; 1];
        near.read_exact(&mut byte).unwrap();
        assert_eq!(byte[0], pvisor_init::api::BRIDGE_READY_BYTE);
    }

    #[test]
    fn standard_stream_aliases_are_process_relative_and_idempotent() {
        let dev = tempfile::tempdir().unwrap();
        ensure_standard_stream_links(dev.path()).unwrap();
        ensure_standard_stream_links(dev.path()).unwrap();
        for (name, target) in [
            ("fd", "/proc/self/fd"),
            ("stdin", "/proc/self/fd/0"),
            ("stdout", "/proc/self/fd/1"),
            ("stderr", "/proc/self/fd/2"),
        ] {
            assert_eq!(
                fs::read_link(dev.path().join(name)).unwrap(),
                Path::new(target)
            );
        }
    }

    #[test]
    fn device_alias_validation_does_not_follow_or_replace_existing_paths() {
        let dev = tempfile::tempdir().unwrap();
        let link = dev.path().join("link");
        let missing = dev.path().join("missing");
        let target = missing.to_str().unwrap();
        ensure_device_alias(&link, target).unwrap();
        ensure_device_alias(&link, target).unwrap();
        assert!(
            !link.exists(),
            "the accepted existing link must remain dangling"
        );
        assert_eq!(fs::read_link(&link).unwrap(), missing);
        assert_eq!(
            ensure_device_alias(&link, "/proc/self/fd/1")
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::write(dev.path().join("stdout"), b"do not replace").unwrap();
        assert_eq!(
            ensure_standard_stream_links(dev.path()).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            fs::read(dev.path().join("stdout")).unwrap(),
            b"do not replace"
        );
    }

    #[test]
    fn attached_input_cancel_joins_without_stdin_eof_or_output_capacity() {
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};
        let (mut source, reader) = UnixStream::pair().unwrap();
        struct Blocked(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Write for Blocked {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                self.0.store(true, std::sync::atomic::Ordering::Release);
                Err(io::ErrorKind::WouldBlock.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let blocked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        source.write_all(b"pending").unwrap();
        let mut pump = AttachedInput::start(reader.as_raw_fd(), Box::new(Blocked(blocked.clone())));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !blocked.load(std::sync::atomic::Ordering::Acquire) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let start = Instant::now();
        pump.finish().unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
        // Also cancel a pump waiting on an idle bootstrap descriptor.
        let (_source, reader) = UnixStream::pair().unwrap();
        let (writer, _sink) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        let mut pump = AttachedInput::start(reader.as_raw_fd(), Box::new(writer));
        pump.finish().unwrap();
    }

    #[test]
    fn attached_input_eof_closes_child_pipe() {
        use std::os::unix::net::UnixStream;
        let (mut source, reader) = UnixStream::pair().unwrap();
        let (writer, mut sink) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        sink.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let mut pump = AttachedInput::start(reader.as_raw_fd(), Box::new(writer));
        source.write_all(b"hello").unwrap();
        drop(source);
        let mut bytes = Vec::new();
        sink.read_to_end(&mut bytes).unwrap();
        pump.finish().unwrap();
        assert_eq!(bytes, b"hello");
    }

    #[test]
    fn only_unset_kernel_hostnames_need_a_boot_default() {
        assert!(default_hostname_needed(b""));
        assert!(default_hostname_needed(b"(none)"));
        assert!(!default_hostname_needed(b"localhost"));
        assert!(!default_hostname_needed(b"custom-host"));
    }

    #[test]
    fn boot_hostnames_are_dns_safe_unique_and_not_loopback_names() {
        let name = hostname_for_boot("01234567-89ab-cdef-0123-456789abcdef\n").unwrap();
        assert_eq!(name, "pvisor-0123456789ab");
        assert_ne!(
            name,
            hostname_for_boot("11234567-89ab-cdef-0123-456789abcdef").unwrap()
        );
        for invalid in [
            "",
            "localhost",
            "01234567-89ab-cdef-0123-456789abcdeg",
            "01234567_89ab-cdef-0123-456789abcdef",
        ] {
            assert!(hostname_for_boot(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn etc_hosts_initializes_empty_regular_file() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("hosts");
        fs::write(&path, "").unwrap();
        assert!(ensure_etc_hosts_at(&path, "pvisor-test").unwrap());
        let text = fs::read_to_string(path).unwrap();
        assert!(text.contains("127.0.0.1\tlocalhost\n"));
        assert!(text.contains("::1\tlocalhost "));
        assert!(text.contains("127.0.0.1\tpvisor-test\n"));
    }

    #[rstest::rstest]
    #[case::dangling(false)]
    #[case::empty_target(true)]
    fn etc_hosts_preserves_symlinks(#[case] target_exists: bool) {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("hosts");
        let target = temporary.path().join("target");
        if target_exists {
            fs::write(&target, "").unwrap();
        }
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(!ensure_etc_hosts_at(&path, "pvisor-test").unwrap());
        assert_eq!(fs::read_link(path).unwrap(), target);
        if target_exists {
            assert_eq!(fs::read(target).unwrap(), b"");
        } else {
            assert!(!target.exists());
        }
    }

    #[test]
    fn etc_hosts_preserves_custom_entries_and_refreshes_generated_hosts() {
        let temporary = tempfile::tempdir().unwrap();
        // A nonempty image-provided hosts file wins.
        let provided = temporary.path().join("provided/hosts");
        fs::create_dir_all(provided.parent().unwrap()).unwrap();
        fs::write(&provided, "10.0.0.1 custom\n").unwrap();
        assert!(!ensure_etc_hosts_at(&provided, "pvisor-test").unwrap());
        assert_eq!(fs::read_to_string(&provided).unwrap(), "10.0.0.1 custom\n");
        // A missing file gets the conventional loopback entries for both
        // families, with the parent directory created when absent.
        let missing = temporary.path().join("nested/etc/hosts");
        assert!(ensure_etc_hosts_at(&missing, "pvisor-test").unwrap());
        let written = fs::read_to_string(&missing).unwrap();
        assert!(written.contains("127.0.0.1\tlocalhost"));
        assert!(written.contains("::1\tlocalhost ip6-localhost ip6-loopback"));
        assert!(written.contains("127.0.0.1\tpvisor-test\n"));
        assert!(ensure_etc_hosts_at(&missing, "pvisor-reboot").unwrap());
        let updated = fs::read_to_string(&missing).unwrap();
        assert!(updated.contains("127.0.0.1\tpvisor-reboot\n"));
        assert!(!updated.contains("pvisor-test"));
        let edited = format!("{updated}10.0.0.1 user-custom\n");
        fs::write(&missing, &edited).unwrap();
        assert!(!ensure_etc_hosts_at(&missing, "pvisor-again").unwrap());
        assert_eq!(fs::read_to_string(&missing).unwrap(), edited);
        let unsafe_name = temporary.path().join("unsafe/hosts");
        ensure_etc_hosts_at(&unsafe_name, "injected\n10.0.0.2 foreign").unwrap();
        assert!(!fs::read_to_string(unsafe_name).unwrap().contains("foreign"));
    }

    #[test]
    fn bootstrap_repairs_every_closed_stdio_combination_without_changing_open_fds() {
        const CHILD: &str = "PVISOR_TEST_BOOTSTRAP_STDIO";
        if std::env::var_os(CHILD).is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "linux::tests::bootstrap_repairs_every_closed_stdio_combination_without_changing_open_fds",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        // Run in an isolated process: neither another test nor a Rust thread
        // may open descriptors between close() and this pre-runtime repair.
        let saved = std::array::from_fn::<_, 3, _>(|fd| unsafe {
            libc::fcntl(fd as i32, libc::F_DUPFD_CLOEXEC, 3)
        });
        assert!(saved.iter().all(|fd| *fd > 2));
        for mask in 0..8 {
            for fd in 0..3 {
                assert_eq!(
                    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
                    0
                );
                if mask & (1 << fd) != 0 {
                    assert_eq!(unsafe { libc::close(fd) }, 0);
                }
            }
            unsafe { repair_standard_fds() };
            for fd in 0..3 {
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
                let missing = mask & (1 << fd) != 0;
                assert_eq!(flags, if missing { 0 } else { libc::FD_CLOEXEC });
                let mut actual: libc::stat = unsafe { std::mem::zeroed() };
                assert_eq!(unsafe { libc::fstat(fd, &mut actual) }, 0);
                if missing {
                    assert_eq!(actual.st_mode & libc::S_IFMT, libc::S_IFCHR);
                    assert_eq!(libc::major(actual.st_rdev), 1);
                    assert_eq!(libc::minor(actual.st_rdev), 3);
                } else {
                    let mut original: libc::stat = unsafe { std::mem::zeroed() };
                    assert_eq!(unsafe { libc::fstat(saved[fd as usize], &mut original) }, 0);
                    assert_eq!(
                        (actual.st_dev, actual.st_ino),
                        (original.st_dev, original.st_ino)
                    );
                }
                assert_eq!(unsafe { libc::dup2(saved[fd as usize], fd) }, fd);
            }
        }
        for fd in saved {
            assert_eq!(unsafe { libc::close(fd) }, 0);
        }
    }

    #[test]
    fn stdio_waits_for_late_port_names_and_new_ports() {
        let directory = tempfile::tempdir().unwrap();
        let class = directory.path().join("virtio-ports");
        fs::create_dir(&class).unwrap();
        // The unnamed console exists first. A named port can exist before
        // its name attribute, and another port can be added later still.
        fs::create_dir(class.join("vport0p0")).unwrap();
        fs::create_dir(class.join("vport0p1")).unwrap();
        let publish = class.clone();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            fs::write(publish.join("vport0p1/name"), "krun-stdout\n").unwrap();
            std::thread::sleep(Duration::from_millis(10));
            fs::create_dir(publish.join("vport0p2")).unwrap();
            fs::write(publish.join("vport0p2/name"), "krun-stderr\n").unwrap();
        });
        let ports =
            wait_stdio_ports(&class, Some([false, true, true]), Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
        assert_eq!(
            ports,
            [
                None,
                Some("/dev/vport0p1".into()),
                Some("/dev/vport0p2".into())
            ]
        );
    }

    #[test]
    fn required_missing_port_fails_instead_of_using_the_console() {
        let directory = tempfile::tempdir().unwrap();
        let error = wait_stdio_ports(directory.path(), Some([false, true, false]), Duration::ZERO)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            wait_stdio_ports(
                &directory.path().join("not-created"),
                Some([false; 3]),
                Duration::ZERO,
            )
            .unwrap(),
            [None, None, None]
        );
    }

    #[test]
    fn workload_preserves_exit_signal_and_limits() {
        let mut config = GuestConfig {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "test \"$(ulimit -n)\" = 32 || exit 41; exit 7".into(),
            ],
            cwd: "/".into(),
            limits: std::collections::BTreeMap::from([("RLIMIT_NOFILE".into(), (32, 32))]),
            ..Default::default()
        };
        assert_eq!(workload(&config, None).unwrap(), 7);
        config.argv[2] = "exit 0".into();
        assert_eq!(workload(&config, None).unwrap(), 0);
        config.argv[2] = "kill -TERM $$".into();
        assert_eq!(workload(&config, None).unwrap(), 143);
        config.argv = vec!["/pvisor-no-such-program".into()];
        assert_eq!(workload(&config, None).unwrap(), 127);
    }
}
