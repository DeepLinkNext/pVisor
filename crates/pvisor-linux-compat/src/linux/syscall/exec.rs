// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::{
    ffi::{CStr, CString},
    os::unix::fs::PermissionsExt,
};

type Vector = *const *const libc::c_char;
const PROBE: &CStr = c"/probe";

pub(in crate::linux) fn exec_child() -> Result<Option<u8>> {
    let mode = env::args_os().next().unwrap_or_default();
    if mode == "compat-seccomp" {
        super::seccomp::check_inherited()?;
        return Ok(Some(0));
    }
    if mode == "compat-coredump-filter" {
        ensure!(fs::read_to_string("/proc/self/coredump_filter")? == "00000013\n");
        return Ok(Some(0));
    }
    if mode == "compat-stack" {
        ensure!(env::args().skip(1).eq(["argument"]) && env::var("STACK_TEST")? == "environment");
        let random = unsafe { libc::getauxval(libc::AT_RANDOM) };
        ensure!(random != 0);
        println!("{}", random as usize % page());
        return Ok(Some(0));
    }
    if mode == "compat-scan" {
        let last = CString::new(env::args().next_back().context("missing argument")?)?;
        let (mut a, mut b, mut c) = (0i32, 0i32, 0u32);
        // SAFETY: the destination types match the three integer conversions.
        ensure!(
            unsafe { libc::sscanf(last.as_ptr(), c"%d:%d:%u".as_ptr(), &mut a, &mut b, &mut c) }
                == 3
        );
        println!("{a}:{b}:{c}");
        return Ok(Some(0));
    }
    if mode == "compat-time-ns" {
        use std::os::unix::fs::MetadataExt;
        let expected = env::args().nth(1).context("namespace ID")?.parse::<u64>()?;
        for name in ["/proc/self/ns/time", "/proc/self/ns/time_for_children"] {
            ensure!(fs::metadata(name)?.ino() == expected);
        }
        return Ok(Some(0));
    }
    if mode == "compat-after-credentials" {
        ensure!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE) } == 1);
        ensure!(unsafe { libc::getgroups(0, ptr::null_mut()) } == 3);
        return Ok(Some(0));
    }
    if mode == "compat-after-thread-exec" {
        // SAFETY: query the replacement image's own IDs and inherited limits.
        unsafe {
            ensure!(libc::gettid() == libc::getpid());
            let mut limit = mem::zeroed();
            ok(libc::getrlimit(libc::RLIMIT_NPROC, &mut limit))?;
            ensure!(limit.rlim_cur == 2 && limit.rlim_max == 2);
        }
        ensure!(wait(child(|| Ok(()))?, 0)? == 0);
        return Ok(Some(0));
    }
    if mode == "compat-inherited-state" {
        inherited_state()?;
        return Ok(Some(0));
    }
    if mode == "compat-signal-state" {
        signal::after_exec()?;
        return Ok(Some(0));
    }
    if mode == "compat-affinity" {
        let cpu = env::args().nth(1).context("missing CPU")?.parse::<u32>()?;
        ensure!(cpu < 64 && scheduler::mask()? == 1u64 << cpu);
        ensure!(unsafe { libc::sched_getcpu() } == cpu as i32);
        return Ok(Some(0));
    }
    if mode == "compat-empty-env" {
        ensure!(env::vars_os().next().is_none());
        return Ok(Some(0));
    }
    if mode == "compat-vectors"
        || env::var_os("COMPAT_EMPTY_ARGV").is_some()
        || env::var_os("COMPAT_EXECFN").is_some()
    {
        // SAFETY: AT_EXECFN points to the NUL-terminated invocation path.
        let path = unsafe { libc::getauxval(libc::AT_EXECFN) as *const libc::c_char };
        ensure!(!path.is_null());
        let path = unsafe { CStr::from_ptr(path) }.to_str()?;
        if let Ok(expected) = env::var("COMPAT_EXECFN") {
            ensure!(path == expected && mode != expected.as_str());
            // Even for a script, /proc/self/exe points at the loaded ELF.
            ensure!(fs::read_link("/proc/self/exe")? == Path::new("/probe"));
            return Ok(Some(0));
        }
        ensure!(path == "/probe");
        if mode == "compat-vectors" {
            let mut vars = env::vars_os();
            let mut count = 0;
            for (i, arg) in env::args_os().enumerate() {
                ensure!(arg.as_encoded_bytes() == argument(i).to_bytes());
                let (key, value) = vars.next().context("missing env entry")?;
                ensure!(
                    format!("{}={}", key.display(), value.display()).as_bytes()
                        == variable(i).to_bytes()
                );
                count += 1;
            }
            ensure!(vars.next().is_none());
            return Ok(Some(count));
        }
        ensure!(env::args_os().len() <= 1 && mode.is_empty());
        return Ok(Some(0));
    }
    Ok(None)
}

fn argument(i: usize) -> &'static CStr {
    if i == 0 {
        c"compat-vectors"
    } else if i % 2 == 1 {
        c"odd"
    } else {
        c"even"
    }
}
fn variable(i: usize) -> &'static CStr {
    if i % 2 == 1 { c"ODD=1" } else { c"EVEN=0" }
}

fn execute(
    fd: i32,
    path: &CStr,
    flags: i32,
    args: Vector,
    vars: Vector,
    expected: i32,
) -> Result<()> {
    let pid = fork()?;
    // SAFETY: only the syscall dereferences the possibly unaligned or
    // protected vectors. A successful call replaces the child, not the runner.
    unsafe {
        if pid == 0 {
            if fd == libc::AT_FDCWD {
                libc::syscall(libc::SYS_execve, path.as_ptr(), args, vars);
            } else {
                libc::syscall(libc::SYS_execveat, fd, path.as_ptr(), args, vars, flags);
            }
            libc::_exit(io::Error::last_os_error().raw_os_error().unwrap_or(127) + 128);
        }
    }
    let status = wait(pid, 0)?;
    ensure!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == expected,
        "expected {expected}, wait={status}"
    );
    Ok(())
}

fn exec(args: Vector, vars: Vector, status: i32) -> Result<()> {
    execute(libc::AT_FDCWD, PROBE, 0, args, vars, status)
}

pub(super) fn register(s: &mut Suite) {
    use std::os::unix::process::CommandExt;
    s.contract("syscall/execve/inherited-state", Scope::Portable, inherit);
    for (name, mode, errno) in [
        ("missing", None, libc::ENOENT),
        ("nonexec", Some(0o600), libc::EACCES),
        ("format", Some(0o700), libc::ENOEXEC),
    ] {
        s.contract(
            format!("syscall/execve/refused-{name}"),
            Scope::Portable,
            move || refused(mode, errno),
        );
    }
    s.contract("syscall/execve/musl-argv-scan", Scope::Portable, || {
        let out = Command::new("/probe")
            .arg0("compat-scan")
            .arg("172:0:22072")
            .output()?;
        ensure!(out.status.success() && out.stdout == b"172:0:22072\n");
        Ok(())
    });
    #[cfg(target_arch = "x86_64")]
    s.contract(
        "syscall/execve/stack-randomization",
        Scope::Portable,
        || {
            let mut offsets = BTreeSet::new();
            for _ in 0..8 {
                let out = Command::new("/probe")
                    .arg0("compat-stack")
                    .arg("argument")
                    .env("STACK_TEST", "environment")
                    .output()?;
                ensure!(out.status.success());
                offsets.insert(std::str::from_utf8(&out.stdout)?.trim().parse::<usize>()?);
            }
            ensure!(offsets.len() > 1, "AT_RANDOM offsets: {offsets:?}");
            Ok(())
        },
    );
    s.contract("syscall/ptrace/unprivileged-exec", Scope::Portable, || {
        nobody()?;
        let pid = child(|| unsafe {
            ensure!(libc::syscall(libc::SYS_ptrace, libc::PTRACE_TRACEME, 0, 0, 0) == 0);
            Err(Command::new("/probe")
                .arg0("compat-empty-env")
                .env_clear()
                .exec()
                .into())
        })?;
        let status = wait(pid, 0)?;
        ensure!(
            libc::WIFSTOPPED(status) && libc::WSTOPSIG(status) == libc::SIGTRAP,
            "status={status}"
        );
        ensure!(unsafe { libc::syscall(libc::SYS_ptrace, libc::PTRACE_CONT, pid, 0, 0) } == 0);
        ensure!(wait(pid, 0)? == 0);
        Ok(())
    });
    for count in [1usize, 15, 16, 17, 33] {
        for position in ["aligned", "unaligned", "cross-page"] {
            s.contract(
                format!("syscall/execve/{count}-{position}"),
                Scope::Portable,
                move || vectors(count, position),
            );
        }
    }
    for item in ["relative", "shebang", "empty-path", "dirfd"] {
        let name = if matches!(item, "empty-path" | "dirfd") {
            "execveat"
        } else {
            "execve"
        };
        s.contract(
            format!("syscall/{name}/execfn-{item}"),
            Scope::Portable,
            move || execfn(item),
        );
    }
    s.contract("syscall/execve/stack-budget", Scope::Portable, budget);
    s.contract("syscall/execve/null-and-fault", Scope::Portable, boundaries);
    s.contract("syscall/setgroups/rollback", Scope::Portable, groups);
    s.contract(
        "syscall/prctl/dumpable-lifecycle",
        Scope::Portable,
        dumpable,
    );
}

fn inherit() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let mut file = tempfile::tempfile_in("/tmp")?;
    file.write_all(b"abc")?;
    file.seek(SeekFrom::Start(1))?;
    let fd = file.as_raw_fd();
    // SAFETY: the open file lives until the child is reaped. Only the child
    // changes session and umask, and its duplicate survives exec.
    unsafe {
        ok(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
        let pid = child(|| {
            let keep = owned(libc::dup(fd))?;
            let sid = ok(libc::setsid())?;
            ensure!(sid == libc::getpid() && libc::getpgrp() == sid);
            ensure!(rc(libc::setsid().into()) == -i64::from(libc::EPERM));
            env::set_current_dir("/tmp")?;
            libc::umask(0o027);
            Err(Command::new("/probe")
                .arg0("compat-inherited-state")
                .arg(sid.to_string())
                .arg(fd.to_string())
                .arg(keep.as_raw_fd().to_string())
                .env_clear()
                .env("ONLY", "replacement")
                .exec()
                .into())
        })?;
        ensure!(wait(pid, 0)? == 0);
        ensure!(libc::fcntl(fd, libc::F_GETFD) == libc::FD_CLOEXEC);
    }
    ensure!(file.stream_position()? == 2 && read_once(&file, 1)? == b"c");
    Ok(())
}

fn inherited_state() -> Result<()> {
    let mut args = env::args().skip(1);
    let mut next = || -> Result<i32> { Ok(args.next().context("missing exec argument")?.parse()?) };
    let (pid, closed, keep) = (next()?, next()?, next()?);
    // SAFETY: fcntl checks the inherited descriptor numbers before any opens.
    // The one-byte destination is writable throughout the read.
    unsafe {
        ensure!(rc(libc::fcntl(closed, libc::F_GETFD).into()) == -i64::from(libc::EBADF));
        ensure!(libc::fcntl(keep, libc::F_GETFD) == 0);
        ensure!(libc::getpid() == pid && libc::getsid(0) == pid && libc::getpgrp() == pid);
        ensure!(libc::umask(0o027) == 0o027);
        let mut byte = 0u8;
        ensure!(libc::read(keep, ptr::from_mut(&mut byte).cast(), 1) == 1 && byte == b'b');
    }
    ensure!(env::current_dir()? == Path::new("/tmp"));
    ensure!(env::vars_os().count() == 1 && env::var("ONLY")? == "replacement");
    Ok(())
}

fn refused(mode: Option<u32>, errno: i32) -> Result<()> {
    let dir = tempfile::tempdir_in("/tmp")?;
    env::set_current_dir(dir.path())?;
    if let Some(mode) = mode {
        fs::write("candidate", b"not an executable")?;
        fs::set_permissions("candidate", fs::Permissions::from_mode(mode))?;
    }
    let mut file = File::create_new("marker")?;
    file.write_all(b"abc")?;
    file.seek(SeekFrom::Start(1))?;
    let fd = file.as_raw_fd();
    let pid = std::process::id();
    let args = [c"candidate".as_ptr(), ptr::null()];
    let vars = [c"ONLY=replacement".as_ptr(), ptr::null()];
    let before: Vec<_> = env::vars_os().collect();
    // SAFETY: this case owns the fixture and both vectors are NUL-terminated.
    // Direct execve avoids a shell fallback on ENOEXEC.
    unsafe {
        ok(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
        let result = rc(libc::syscall(
            libc::SYS_execve,
            c"candidate".as_ptr(),
            args.as_ptr(),
            vars.as_ptr(),
        ));
        ensure!(
            result == -i64::from(errno),
            "execve returned {result}, expected -{errno}"
        );
        ensure!(libc::fcntl(fd, libc::F_GETFD) == libc::FD_CLOEXEC);
    }
    ensure!(std::process::id() == pid && env::current_dir()? == dir.path());
    ensure!(env::vars_os().eq(before));
    ensure!(file.stream_position()? == 1 && read_once(&file, 3)? == b"bc");
    Ok(())
}

fn vectors(count: usize, position: &str) -> Result<()> {
    let args = Guard::new()?;
    let vars = Guard::new()?;
    let width = size_of::<usize>();
    let start = match position {
        "aligned" => (count + 1) * width,
        "unaligned" => (count + 1) * width + 1,
        _ => page() + width / 2,
    };
    let fill = |g: &Guard, value: fn(usize) -> &'static CStr| -> Vector {
        // SAFETY: both arrays fit within the two writable pages, even when unaligned.
        unsafe {
            let array = g.end.sub(start).cast::<*const libc::c_char>();
            for i in 0..count {
                array.add(i).write_unaligned(value(i).as_ptr());
            }
            array.add(count).write_unaligned(ptr::null());
            array
        }
    };
    exec(fill(&args, argument), fill(&vars, variable), count as i32)
}

fn execfn(item: &str) -> Result<()> {
    env::set_current_dir("/")?;
    let args = [c"not-the-filename".as_ptr(), ptr::null()];
    let check = |fd, path: &CStr, flags, expected: String| {
        let env = CString::new(format!("COMPAT_EXECFN={expected}"))?;
        execute(
            fd,
            path,
            flags,
            args.as_ptr(),
            [env.as_ptr(), ptr::null()].as_ptr(),
            0,
        )
    };
    match item {
        "relative" => check(libc::AT_FDCWD, c"./probe", 0, "./probe".into()),
        "shebang" => {
            let script = "/tmp/execfn";
            fs::write(script, b"#!/probe\n")?;
            fs::set_permissions(script, fs::Permissions::from_mode(0o700))?;
            check(libc::AT_FDCWD, c"/tmp/execfn", 0, script.into())?;
            fs::remove_file(script)?;
            Ok(())
        }
        "empty-path" => {
            let f = unsafe { owned(libc::open(PROBE.as_ptr(), libc::O_PATH | libc::O_CLOEXEC))? };
            let fd = f.as_raw_fd();
            check(fd, c"", libc::AT_EMPTY_PATH, format!("/dev/fd/{fd}"))
        }
        _ => {
            let f = File::open("/")?;
            let fd = f.as_raw_fd();
            check(fd, c"probe", 0, format!("/dev/fd/{fd}/probe"))
        }
    }
}

fn budget() -> Result<()> {
    // SAFETY: stack limit changes are scoped to this single case and its children.
    unsafe {
        let mut limit: libc::rlimit = mem::zeroed();
        ok(libc::getrlimit(libc::RLIMIT_STACK, &mut limit))?;
        limit.rlim_cur = 512 * 1024;
        ok(libc::setrlimit(libc::RLIMIT_STACK, &limit))?;
    }
    let chunk = CString::new(vec![b'a'; 65535])?;
    let args = [c"compat-empty-env".as_ptr(), chunk.as_ptr(), ptr::null()];
    exec(args.as_ptr(), ptr::null(), 0)?;
    exec(
        args.as_ptr(),
        [chunk.as_ptr(), ptr::null()].as_ptr(),
        128 + libc::E2BIG,
    )?;
    let mut many = vec![c"".as_ptr(); 16385];
    many[0] = c"unexpected-exec".as_ptr();
    many[16384] = ptr::null();
    exec(many.as_ptr(), ptr::null(), 128 + libc::E2BIG)
}

fn boundaries() -> Result<()> {
    let guard = Guard::new()?;
    let empty = [c"compat-empty-env".as_ptr(), ptr::null()];
    let vars = [c"COMPAT_EMPTY_ARGV=1".as_ptr(), ptr::null()];
    let long = CString::new(vec![b'x'; 32 * page()])?;
    // SAFETY: all pointer writes end before the guard page. Invalid vectors
    // are passed to execve via raw pointers only.
    unsafe {
        let last = guard.end.cast::<*const libc::c_char>().sub(1);
        last.write(ptr::null());
        for end in [ptr::null(), last as Vector] {
            exec(empty.as_ptr(), end, 0)?;
            exec(end, vars.as_ptr(), 0)?;
        }
        last.write(argument(0).as_ptr());
        exec(last, ptr::null(), 128 + libc::EFAULT)?;
        exec(empty.as_ptr(), last, 128 + libc::EFAULT)?;
        exec(
            guard.end.sub(size_of::<usize>() / 2).cast(),
            ptr::null(),
            128 + libc::EFAULT,
        )?;
        last.sub(1).write(long.as_ptr());
        last.write(ptr::null());
        exec(last.sub(1), ptr::null(), 128 + libc::E2BIG)?;
        exec(empty.as_ptr(), last.sub(1), 128 + libc::E2BIG)?;
    }
    Ok(())
}

fn groups() -> Result<()> {
    // SAFETY: only the case's supplementary groups change. The oversized
    // count must be rejected before Linux copies a group array.
    unsafe {
        let mut ids = [17u32, 8, 17];
        ensure!(libc::syscall(libc::SYS_setgroups, 3, ids.as_ptr()) == 0);
        ids[1] = u32::MAX;
        for n in [3, 65537] {
            ensure!(
                rc(libc::syscall(libc::SYS_setgroups, n, ids.as_ptr())) == -i64::from(libc::EINVAL)
            );
        }
        ensure!(rc(libc::syscall(libc::SYS_setgroups, 1, 0)) == -i64::from(libc::EFAULT));
        ensure!(libc::getgroups(0, ptr::null_mut()) == 3);
        ensure!(
            rc(libc::getgroups(2, ids.as_mut_ptr()).into()) == -i64::from(libc::EINVAL)
                && ids[0] == 17
        );
        ensure!(libc::getgroups(3, ids.as_mut_ptr()) == 3 && ids == [8, 17, 17]);
        let path = "/dev/shm/group-access";
        let f = File::create_new(path)?;
        ok(libc::fchown(f.as_raw_fd(), 0, 17))?;
        ok(libc::fchmod(f.as_raw_fd(), 0o040))?;
        drop(f);
        for member in [false, true] {
            let pid = child(|| {
                if !member {
                    ok(libc::setgroups(0, ptr::null()))?;
                }
                ok(libc::setgid(23))?;
                ok(libc::setuid(42))?;
                if member {
                    File::open(path)?;
                } else {
                    ensure!(File::open(path).unwrap_err().raw_os_error() == Some(libc::EACCES));
                }
                Ok(())
            })?;
            ensure!(wait(pid, 0)? == 0);
        }
        fs::remove_file(path)?;
    }
    Ok(())
}

fn dumpable() -> Result<()> {
    // SAFETY: process attributes only affect the case. Join before forking.
    unsafe {
        ensure!(
            libc::prctl(libc::PR_GET_DUMPABLE) == 1 && libc::getgroups(0, ptr::null_mut()) == 0
        );
        groups()?;
        let task = std::thread::spawn(|| libc::prctl(libc::PR_SET_DUMPABLE, 0i64));
        ensure!(task.join().unwrap() == 0 && libc::prctl(libc::PR_GET_DUMPABLE) == 0);
        ensure!(rc(libc::prctl(libc::PR_SET_DUMPABLE, 2i64).into()) == -i64::from(libc::EINVAL));
        ensure!(libc::prctl(libc::PR_GET_DUMPABLE) == 0);
        let pid = child(|| {
            ensure!(libc::prctl(libc::PR_GET_DUMPABLE) == 0);
            ok(libc::prctl(libc::PR_SET_DUMPABLE, 1i64))?;
            ok(libc::setgroups(0, ptr::null()))?;
            ensure!(
                libc::getgroups(0, ptr::null_mut()) == 0 && libc::prctl(libc::PR_GET_DUMPABLE) == 1
            );
            ok(libc::setgid(23))?;
            ensure!(libc::prctl(libc::PR_GET_DUMPABLE) == 0);
            Ok(())
        })?;
        ensure!(wait(pid, 0)? == 0);
        ensure!(
            libc::prctl(libc::PR_GET_DUMPABLE) == 0 && libc::getgroups(0, ptr::null_mut()) == 3
        );
    }
    exec(
        [c"compat-after-credentials".as_ptr(), ptr::null()].as_ptr(),
        ptr::null(),
        0,
    )
}
