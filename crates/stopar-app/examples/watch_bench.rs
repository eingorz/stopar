//! How much "find what writes" slows down a program: `cargo run --release -p stopar-app --example watch_bench`.
//!
//! One thread of the test program computes at full speed and writes to the watched value in every round, or
//! once in so many rounds. Its rounds are counted without the search, with it, and after it.

use std::{
    collections::HashMap,
    error::Error,
    fs,
    process::{Child, Command as Process, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_app::{Command, Origin, Reply, Session, Watching};
use stopar_target::Memory;

const RUNS: usize = 7;
const MEASURE: Duration = Duration::from_millis(500);

struct Program {
    child: Child,
    addresses: HashMap<String, u64>,
    memory: Memory,
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start() -> Result<Program, Box<dyn Error>> {
    let report = stopar_testprogs::run::dir().join("report");
    let child = Process::new(stopar_testprogs::linux64()?)
        .args(["--hot", &format!("--report={}", report.display())])
        .stdin(Stdio::null())
        .spawn()?;
    let text = loop {
        let text = fs::read_to_string(&report).unwrap_or_default();
        if text.ends_with(" .\n") {
            break text;
        }
        sleep(Duration::from_millis(5));
    };
    let pairs = text.split(' ').filter_map(|p| p.split_once('='));
    let addresses = pairs.map(|(k, v)| Ok((k.to_owned(), u64::from_str_radix(v, 16)?)));
    let addresses = addresses.collect::<Result<_, std::num::ParseIntError>>()?;
    let memory = Memory::open(child.id() as i32)?;
    Ok(Program { child, addresses, memory })
}

/// Rounds in a second.
fn speed(program: &Program) -> Result<f64, Box<dyn Error>> {
    let ticks = || program.memory.read_u64(program.addresses["hot_ticks"]);
    let (start, before) = (Instant::now(), ticks()?);
    sleep(MEASURE);
    Ok((ticks()? - before) as f64 / start.elapsed().as_secs_f64())
}

fn spread(mut values: Vec<f64>, digits: usize) -> String {
    values.sort_by(f64::total_cmp);
    let (low, high) = (values[0], values[values.len() - 1]);
    format!("{:.digits$} ({low:.digits$}–{high:.digits$})", values[values.len() / 2])
}

fn main() -> Result<(), Box<dyn Error>> {
    let program = start()?;
    let mut session = Session::default();
    session.execute(Origin::User, Command::Attach { pid: program.child.id() as i32 })?;
    println!("| Writes a second without the search | Speed while watched, % | Speed after it, % | Time watched, % |");
    println!("|---|---|---|---|");
    let addr = program.addresses["hot_hp"];
    for every in [1u32, 1_000, 100_000, 1_000_000] {
        program.memory.write(program.addresses["hot_every"], &every.to_le_bytes())?;
        sleep(Duration::from_millis(50));
        let (mut rates, mut during, mut after, mut shares) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for _ in 0..RUNS {
            let before = speed(&program)?;
            let watch = Command::Watch { addr, len: 4, access: Watching::Write, name: String::new() };
            let Reply::Watching(id) = session.execute(Origin::User, watch)? else { unreachable!() };
            // The first burst is let through whole.
            sleep(Duration::from_millis(100));
            during.push(speed(&program)? / before * 100.);
            let Reply::Watches(all) = session.execute(Origin::User, Command::Watches)? else { unreachable!() };
            shares.push(f64::from(all[0].share) * 100.);
            session.execute(Origin::User, Command::ForgetWatch { id })?;
            after.push(speed(&program)? / before * 100.);
            rates.push(before / f64::from(every));
        }
        let [rates, during, after, shares] =
            [(rates, 0), (during, 1), (after, 1), (shares, 1)].map(|(v, d)| spread(v, d));
        println!("| {rates} | {during} | {after} | {shares} |");
    }
    drop(program);
    stopar_testprogs::run::finish();
    Ok(())
}
