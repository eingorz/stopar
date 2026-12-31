//! Measures scans of 1 GB in a test program. Run it alone, on an idle machine:
//!
//! ```sh
//! cargo run --release -p stopar-app --example scan_bench
//! ```
//!
//! The memory is 40 % zeros, 25 % small integers, 20 % floats and 15 % random bytes. Each number
//! is the median of the runs with the lowest and the highest in brackets.

use std::{
    error::Error,
    fs,
    io::{BufRead, BufReader},
    process::{Child, Command as Program, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_app::{
    Command, Config, Group, JobState, Origin, Reply, Selection, Session, Summary,
    core::{Compare, FloatMatch, Kind, ValueType},
};
use stopar_target::Memory;

const RUNS: usize = 7;

struct Target(Child);

impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Bench {
    session: Session,
    memory: Memory,
    ticks: u64,
}

struct Sample {
    summary: Summary,
    /// Highest memory use of this process, in bytes.
    peak: u64,
    /// Disk space the step added.
    disk: u64,
    /// Loops of the target per second.
    pace: f64,
}

impl Bench {
    fn disk(&mut self) -> Result<u64, Box<dyn Error>> {
        let Reply::Scan(info) = self.session.execute(Origin::User, Command::ScanInfo)? else { unreachable!() };
        Ok(info.disk_used)
    }

    fn step(&mut self, command: Command) -> Result<Sample, Box<dyn Error>> {
        let disk = self.disk()?;
        // Resets the peak below.
        fs::write("/proc/self/clear_refs", "5")?;
        let (start, ticks) = (Instant::now(), self.memory.read_u64(self.ticks)?);
        self.session.execute(Origin::User, command)?;
        let wait = Command::WaitJob { time: Duration::from_secs(60) };
        let summary = match self.session.execute(Origin::User, wait)? {
            Reply::Job(JobState::Finished(summary)) => summary,
            other => return Err(format!("{other:?}").into()),
        };
        let pace = (self.memory.read_u64(self.ticks)? - ticks) as f64 / start.elapsed().as_secs_f64();
        let status = fs::read_to_string("/proc/self/status")?;
        let peak = status.lines().find_map(|l| l.strip_prefix("VmHWM:")).ok_or("no VmHWM")?;
        let peak = peak.trim().trim_end_matches(" kB").parse::<u64>()? * 1024;
        Ok(Sample { summary, peak, disk: self.disk()? - disk, pace })
    }
}

fn spread(mut values: Vec<f64>, digits: usize) -> String {
    values.sort_by(f64::total_cmp);
    let (low, middle, high) = (values[0], values[values.len() / 2], values[values.len() - 1]);
    format!("{middle:.digits$} [{low:.digits$}, {high:.digits$}]")
}

fn main() -> Result<(), Box<dyn Error>> {
    let program = stopar_testprogs::linux64()?;
    let mut child = Program::new(program).arg("--fill=1024").stdout(Stdio::piped()).spawn()?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line)?;
    let target = Target(child);
    let ticks = line.split(' ').find_map(|f| f.strip_prefix("ticks=")).ok_or("no address")?;
    let config = Config { disk_limit: 32 << 30, ..Config::default() };
    println!("{} threads, {RUNS} runs", config.threads);
    let pid = target.0.id() as i32;
    let mut bench =
        Bench { session: Session::new(config), memory: Memory::open(pid)?, ticks: u64::from_str_radix(ticks, 16)? };
    bench.session.execute(Origin::User, Command::Attach { pid })?;

    let before = bench.memory.read_u64(bench.ticks)?;
    sleep(Duration::from_secs(2));
    println!("target alone: {:.0} loops/s", (bench.memory.read_u64(bench.ticks)? - before) as f64 / 2.0);

    let first = |value_type, compare| Command::FirstScan {
        value_type,
        compare,
        float_match: FloatMatch::Rounded,
        step: None,
        selection: Selection::default(),
    };
    let next = |compare| Command::NextScan { compare, float_match: FloatMatch::Rounded };
    let int = ValueType::Number(Kind::Bytes4);
    let float = ValueType::Number(Kind::Float);
    let exact = |v: &str| Compare::Exact(v.into());
    let scenarios = [
        ("4 Bytes, first: exact 100", first(int, exact("100"))),
        ("4 Bytes, next: exact 100", next(exact("100"))),
        ("Float, first: exact 100", first(float, exact("100"))),
        ("Float, next: exact 100", next(exact("100"))),
        ("All types, first: exact 100", first(ValueType::All, exact("100"))),
        ("All types, next: exact 100", next(exact("100"))),
        ("4 Bytes, first: unknown value", first(int, Compare::Unknown)),
        ("4 Bytes, next: unchanged", next(Compare::Unchanged)),
        ("Snapshot", Command::TakeSnapshot { group: Group::Before, selection: Selection::default() }),
    ];
    println!("| Scan | Results | Time, s | Peak RAM, MB | Disk, MB | Target, loops/s |\n|---|---|---|---|---|---|");
    let mut samples: Vec<Vec<Sample>> = scenarios.iter().map(|_| Vec::new()).collect();
    for _ in 0..RUNS {
        for ((_, command), samples) in scenarios.iter().zip(&mut samples) {
            // A first scan replaces the results before it; delete them first so that only the new ones count.
            if matches!(command, Command::FirstScan { .. }) {
                bench.session.execute(Origin::User, Command::ClearScan)?;
            }
            samples.push(bench.step(command.clone())?);
        }
        let Reply::Scan(info) = bench.session.execute(Origin::User, Command::ScanInfo)? else { unreachable!() };
        bench.session.execute(Origin::User, Command::RemoveSnapshot { id: info.snapshots[0].id })?;
        sleep(Duration::from_millis(500));
    }
    for ((name, _), samples) in scenarios.iter().zip(&samples) {
        let column = |digits, value: &dyn Fn(&Sample) -> f64| spread(samples.iter().map(value).collect(), digits);
        println!(
            "| {name} | {} | {} | {} | {} | {} |",
            samples[0].summary.results,
            column(3, &|s| s.summary.elapsed.as_secs_f64()),
            column(0, &|s| s.peak as f64 / 1e6),
            column(0, &|s| s.disk as f64 / 1e6),
            column(0, &|s| s.pace),
        );
    }
    let stats = &samples[0][0].summary.stats;
    println!("read {:.0} MB in each first scan, {} bytes failed", stats.bytes_read as f64 / 1e6, stats.bytes_failed);
    Ok(())
}
