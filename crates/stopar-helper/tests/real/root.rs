//! The helper with root rights. Without a password it runs as root of a user namespace of its own, in
//! which the user and an unrelated process of the user exist as well; for the kernel's checks between
//! them that is the same situation as after `pkexec`.

use crate::{
    checks::{self, Outcome, ensure, wait_until},
    rig::{self, HELPER, Kind, Options, Prefix, Rig, Via, tmp},
};
use std::{
    env, fs,
    io::{self, PipeReader, PipeWriter, Read, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::LazyLock,
    thread,
};
use stopar_helper::{Client, Error, protocol::FailKind};
use stopar_testprogs::run::SHARED;

fn ids() -> (u32, u32) {
    // SAFETY: only reads the identity of the process.
    unsafe { (libc::getuid(), libc::getgid()) }
}

/// First subordinate UID and GID of the user.
static SUBORDINATE: LazyLock<Option<(u32, u32)>> = LazyLock::new(|| {
    let name = String::from_utf8(Command::new("id").arg("-un").output().ok()?.stdout).ok()?;
    let first = |file, id: u32| {
        let text = fs::read_to_string(file).ok()?;
        let mut lines = text.lines().map(|l| l.split(':').collect::<Vec<_>>());
        lines.find(|l| l.len() == 3 && (l[0] == name.trim() || l[0] == id.to_string()))?[1].parse().ok()
    };
    Some((first("/etc/subuid", ids().0)?, first("/etc/subgid", ids().1)?))
});

/// Becomes root of a new namespace in which the user keeps its own UID.
fn namespace() -> Option<Command> {
    let ((uid, gid), (root, root_group)) = (ids(), (*SUBORDINATE)?);
    let mut command = Command::new("unshare");
    command.args(["--user", "--setuid=0", "--setgid=0"]);
    command.args([format!("--map-users=0:{root}:1"), format!("--map-users={uid}:{uid}:1")]);
    command.args([format!("--map-groups=0:{root_group}:1"), format!("--map-groups={gid}:{gid}:1"), "--".into()]);
    Some(command)
}

/// Why this cannot run here.
pub fn missing() -> Option<String> {
    let works = |mut c: Command| c.arg("true").stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    let available = ids().0 != 0 && namespace().is_some_and(works) && rig::on_path("setpriv");
    (!available).then(|| "subordinate user IDs are not available".into())
}

fn in_namespace(role: &str, kind: Kind) -> Outcome {
    let mut prefix = Prefix::take(kind.platform);
    let (uid, gid) = ids();
    let output = namespace()
        .ok_or("no subordinate user IDs")?
        .arg(env::current_exe()?)
        .args(["--role", "root", role, &kind.name(), &uid.to_string(), &gid.to_string()])
        .env(SHARED, tmp())
        .envs(prefix.as_ref().map(|p| (rig::PREFIX, &p.dir)))
        .stdin(Stdio::null())
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    ensure!(output.status.success() && text.trim() == "ok", "{text}");
    if let Some(prefix) = &mut prefix {
        prefix.clean = true;
    }
    Ok(())
}

pub fn works_and_gives_up_root(kind: Kind) -> Outcome {
    in_namespace("works", kind)
}

pub fn refuses_protected_processes(kind: Kind) -> Outcome {
    in_namespace("refuses", kind)
}

/// Runs in the namespace as its root and prints `ok`.
pub fn role(args: &[String]) {
    let (kind, uid, gid) = (Kind::parse(&args[1]), args[2].parse().unwrap(), args[3].parse().unwrap());
    // Like the window, we are the user. Only the saved ID lets us become root to start the helper.
    // SAFETY: changes only the identity of this process; the arguments are valid.
    let done = unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) == 0
            && libc::setgroups(1, &gid) == 0
            && libc::setresgid(gid, gid, 0) == 0
            && libc::setresuid(uid, uid, 0) == 0
    };
    assert!(done, "cannot become the user: {}", io::Error::last_os_error());
    let result = match args[0].as_str() {
        "works" => works(kind, uid),
        _ => refuses(kind, uid, gid),
    };
    match result {
        Ok(()) => println!("ok"),
        Err(e) => println!("{}", e.message().unwrap_or("failed")),
    }
}

/// Runs in a child before `exec`.
fn become_root() -> io::Result<()> {
    // SAFETY: only system calls; the saved ID of the parent is root.
    let done = unsafe { libc::setresuid(0, 0, 0) == 0 && libc::setresgid(0, 0, 0) == 0 };
    if done { Ok(()) } else { Err(io::Error::last_os_error()) }
}

fn as_root(mut command: Command) -> Command {
    // SAFETY: `become_root` makes only system calls.
    unsafe { command.pre_exec(become_root) };
    command
}

/// What `pkexec` does after the password: the helper as root, with the UID of the user.
fn root_helper(uid: u32) -> Command {
    let mut command = as_root(Command::new(HELPER));
    command.env("PKEXEC_UID", uid.to_string());
    command
}

fn works(kind: Kind, uid: u32) -> Outcome {
    for wrong in ["", "0", &(uid + 1).to_string()] {
        let mut command = root_helper(uid);
        command.env("PKEXEC_UID", wrong).stderr(Stdio::null());
        ensure!(Client::start(command).is_err(), "the helper accepted the user {wrong:?}");
    }
    let rig = Rig::start(kind, Via::Test, Options::default());
    let mut direct = Client::start(stopar_helper::direct(Path::new(HELPER)))?;
    match direct.open(rig.pid) {
        Err(e) if e.is(FailKind::Permission) => {}
        other => return Err(format!("the process is open even without root: {other:?}").into()),
    }
    drop(direct);
    hook_and_crash(kind, &rig, root_helper(uid))
}

/// A hook through a helper that started as root, and its crash.
fn hook_and_crash(kind: Kind, rig: &Rig, helper: Command) -> Outcome {
    let before = checks::code(rig)?;
    let mut client = Client::start(helper)?;
    gave_up_root(client.worker)?;
    gave_up_root(status(client.worker, "PPid")?.parse()?)?;
    let mem = client.open(rig.pid)?;
    let site = rig.addr("hook_site");
    let hook = checks::install(&mut client, &mem, site, kind.bits, false)?;
    checks::hook_works(rig, &hook)?;
    client.revert(hook.patch)?;
    ensure!(checks::site_is_original(rig), "the bytes were not restored");
    let hook = checks::install(&mut client, &mem, site, kind.bits, false)?;
    checks::hook_works(rig, &hook)?;
    checks::kill(client.worker, libc::SIGKILL);
    match client.wait_for_crash() {
        Error::HelperDied { restored: 1, problems } if problems.is_empty() => {}
        e => return Err(format!("watchdog: {e:?}").into()),
    }
    checks::code_unchanged(rig, &before)?;
    checks::hp_falls(rig)?;
    checks::runs(rig)
}

fn status(pid: i32, field: &str) -> Result<String, libtest_mimic::Failed> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    let line = status.lines().find_map(|l| l.strip_prefix(field)?.strip_prefix(':'));
    Ok(line.ok_or(format!("{field} is missing"))?.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The process runs as the user, may do nothing extra but ptrace and cannot get more.
fn gave_up_root(pid: i32) -> Outcome {
    // SAFETY: only reads the identity of the process.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let ptrace = format!("{:016x}", 1 << 19);
    let none = format!("{:016x}", 0);
    let expected = [
        ("Uid", [uid; 4].map(|id| id.to_string()).join(" ")),
        ("Gid", [gid; 4].map(|id| id.to_string()).join(" ")),
        ("Groups", status(std::process::id() as i32, "Groups")?),
        ("CapInh", none.clone()),
        ("CapPrm", ptrace.clone()),
        ("CapEff", ptrace),
        ("CapBnd", none.clone()),
        ("CapAmb", none),
        ("NoNewPrivs", "1".into()),
    ];
    for (field, value) in expected {
        let actual = status(pid, field)?;
        ensure!(actual == value, "{field} of the helper is {actual}, expected {value}");
    }
    let owner = std::os::unix::fs::MetadataExt::uid(&fs::metadata(format!("/proc/{pid}/status"))?);
    ensure!(owner == 0, "other programs of the user may read the helper");
    Ok(())
}

/// The kernel would let a root helper into all of these, so it must refuse them itself.
fn refuses(kind: Kind, uid: u32, gid: u32) -> Outcome {
    let rig = Rig::start(kind, Via::Test, Options::default());
    let actions = rig.mem.read_u32(rig.addr("actions"))?;
    rig.act(4);
    wait_until("dumps are disabled", || rig.mem.read_u32(rig.addr("actions")).is_ok_and(|now| now > actions))?;
    refused("disabled dumps", rig.pid, uid)?;
    checks::runs(&rig)?;

    let program = kind.program()?;
    let user = |args: &[String]| {
        let mut command = as_root(Command::new("setpriv"));
        command.arg("--clear-groups").args(args).arg(program);
        command
    };
    let (uid_arg, gid_arg) = (format!("--reuid={uid}"), format!("--regid={gid}"));
    refused_program("another user", as_root(Command::new(program)), uid)?;
    refused_program("another group", user(&[uid_arg.clone(), "--regid=0".into()]), uid)?;
    let capability = ["--inh-caps=+net_raw".into(), "--ambient-caps=+net_raw".into()];
    refused_program("a capability", user(&[&[uid_arg, gid_arg][..], &capability].concat()), uid)?;
    let (command, mapper) = in_namespace_of_root(program, uid, gid)?;
    refused_program("a namespace of another user", command, uid)?;
    mapper.join().map_err(|_| "mapping of users failed")?;

    // The same way of starting without anything extra is accepted, so the refusals are not accidental.
    let plain = user(&[format!("--reuid={uid}"), format!("--regid={gid}")]);
    let opened = with_program("plain", plain, uid)?;
    ensure!(opened.is_ok(), "an ordinary process: {opened:?}");
    Ok(())
}

fn refused_program(what: &str, command: Command, uid: u32) -> Outcome {
    match with_program(what, command, uid)? {
        Err(e) if e.is(FailKind::NotOwned) => Ok(()),
        other => Err(format!("{what}: {other:?}").into()),
    }
}

fn refused(what: &str, pid: i32, uid: u32) -> Outcome {
    match Client::start(root_helper(uid))?.open(pid) {
        Err(e) if e.is(FailKind::NotOwned) => Ok(()),
        other => Err(format!("{what}: {other:?}").into()),
    }
}

/// Starts a program, waits until it really runs and tries to open it through the root helper.
fn with_program(
    what: &str,
    mut command: Command,
    uid: u32,
) -> Result<Result<stopar_target::Memory, Error>, libtest_mimic::Failed> {
    let (mut started, writer) = io::pipe()?;
    // The first line of the test program goes to stdout.
    let mut child = command.arg("--life=20").stdin(Stdio::null()).stdout(writer).spawn()?;
    drop(command);
    let running = started.read(&mut [0; 64])? > 0;
    let opened = Client::start(root_helper(uid)).map(|mut helper| helper.open(child.id() as i32));
    let ended = child.try_wait()?;
    // Some of the programs belong to another user.
    set_effective_uid(0)?;
    let killed = child.kill();
    set_effective_uid(uid)?;
    killed?;
    child.wait()?;
    ensure!(running && ended.is_none(), "{what}: the program did not run");
    Ok(opened?)
}

/// Of this thread only: libc would change all of them, the raw call does not.
fn set_effective_uid(uid: u32) -> io::Result<()> {
    // SAFETY: only a system call; -1 leaves the real and the saved ID alone.
    if unsafe { libc::syscall(libc::SYS_setresuid, -1, uid, -1) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// The program runs as the user, but root created the user namespace in which it runs.
fn in_namespace_of_root(program: &str, uid: u32, gid: u32) -> io::Result<(Command, thread::JoinHandle<()>)> {
    let (ready, tell_ready): (PipeReader, PipeWriter) = io::pipe()?;
    let (mapped, tell_mapped) = io::pipe()?;
    let mapper = thread::spawn(move || {
        let (mut ready, mut tell_mapped) = (ready, tell_mapped);
        let mut pid = [0; 4];
        ready.read_exact(&mut pid).unwrap();
        let pid = i32::from_ne_bytes(pid);
        set_effective_uid(0).unwrap();
        fs::write(format!("/proc/{pid}/uid_map"), format!("{uid} {uid} 1")).unwrap();
        fs::write(format!("/proc/{pid}/gid_map"), format!("{gid} {gid} 1")).unwrap();
        tell_mapped.write_all(&[1]).unwrap();
    });
    let mut command = Command::new(program);
    // SAFETY: only system calls on descriptors that the closure owns.
    unsafe {
        command.pre_exec(move || {
            become_root()?;
            if libc::unshare(libc::CLONE_NEWUSER) < 0 {
                return Err(io::Error::last_os_error());
            }
            (&tell_ready).write_all(&libc::getpid().to_ne_bytes())?;
            (&mapped).read_exact(&mut [0])?;
            if libc::setresgid(gid, gid, gid) < 0 || libc::setresuid(uid, uid, uid) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((command, mapper))
}

/// The same through `pkexec`. Installed Stopar starts only the installed helper; that this test may start
/// the one just built is possible only here, in the code of the test.
pub fn with_password(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Test, Options::default());
    let mut helper = Command::new("/usr/bin/pkexec");
    helper.arg(HELPER);
    hook_and_crash(kind, &rig, helper)
}
