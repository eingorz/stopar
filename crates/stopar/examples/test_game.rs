//! A harmless program to try Stopar on: it has a health of 100, and Enter takes 13 of it.
//!
//! It runs in a user namespace of its own, like games in Proton, so Stopar may open it without a password.

use std::{
    error::Error,
    fs, io,
    path::Path,
    process::{Command, Stdio},
    thread::sleep,
    time::Duration,
};
use stopar_app::{Command as Do, Origin, Reply, Session};

fn main() -> Result<(), Box<dyn Error>> {
    let program = stopar_testprogs::linux64()?;
    let own = std::env::current_exe()?;
    // Stopar lists programs below a folder of that name as games.
    let dir = own.parent().unwrap_or(Path::new(".")).join("games");
    fs::create_dir_all(&dir)?;
    let (game, report) = (dir.join("Stopar Test Game"), dir.join("report"));
    let _ = fs::remove_file(&report);
    fs::copy(program, &game)?;
    let mut child = Command::new("unshare")
        .args(["--user", "--map-current-user", "--"])
        .arg(&game)
        .arg("--life=3600")
        .arg(format!("--report={}", report.display()))
        .stdin(Stdio::null())
        .spawn()?;
    let text = loop {
        let text = fs::read_to_string(&report).unwrap_or_default();
        if text.ends_with(".\n") {
            break text;
        }
        if let Some(status) = child.try_wait()? {
            return Err(format!("the test game did not start: {status}").into());
        }
        sleep(Duration::from_millis(20));
    };
    let address = |name: &str| {
        let value = text.split(' ').find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='));
        u64::from_str_radix(value.unwrap_or_default(), 16)
    };
    let (health, action) = (address("health")?, address("action")?);
    let mut session = Session::default();
    session.execute(Origin::User, Do::Attach { pid: child.id() as i32 })?;
    println!("Stopar Test Game runs for an hour. Enter takes 13 health, q ends it.");
    loop {
        if let Reply::Bytes(bytes) = session.execute(Origin::User, Do::ReadMemory { addr: health, len: 4 })? {
            println!("Health: {}", f32::from_le_bytes(bytes[..4].try_into()?));
        }
        let mut line = String::new();
        if io::stdin().read_line(&mut line)? == 0 || line.trim() == "q" {
            break;
        }
        session.execute(Origin::User, Do::WriteMemory { addr: action, bytes: 1i32.to_le_bytes().into() })?;
        sleep(Duration::from_millis(200));
    }
    child.kill()?;
    child.wait()?;
    Ok(())
}
