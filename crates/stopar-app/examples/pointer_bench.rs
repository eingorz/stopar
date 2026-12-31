//! Measures pointer scans in a test program with 1.2 GB of memory and 24 million pointers. Run it alone, on
//! an idle machine; it takes less than a minute:
//!
//! ```sh
//! cargo run --release -p stopar-app --example pointer_bench
//! ```
//!
//! The program has 8 million objects of 96 bytes with three pointers each, most of them to objects nearby,
//! 64 static pointers, and 400 MB of other values. Each run starts it twice: paths are found in the first
//! process and checked in the second one. Each number is the median, with the lowest and the highest.

use std::{
    error::Error,
    fs,
    io::{BufRead, BufReader},
    process::{Child, Command as Program, Stdio},
    time::Duration,
};
use stopar_app::{
    Command, Config, JobState, Origin, PathOptions, PathsInfo, Reply, Session, Summary, ValueKind, core::Kind,
};

const RUNS: usize = 5;

struct Target {
    child: Child,
    object: u64,
}

impl Target {
    fn start() -> Result<Self, Box<dyn Error>> {
        let program = stopar_testprogs::linux64()?;
        let mut child = Program::new(program).args(["--graph=8000", "--fill=400"]).stdout(Stdio::piped()).spawn()?;
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line)?;
        let object = line.split(' ').find_map(|f| f.strip_prefix("object=")).ok_or("no address")?;
        Ok(Self { object: u64::from_str_radix(object, 16)?, child })
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Sample {
    seconds: f64,
    /// Highest memory use of this process, in megabytes.
    peak: f64,
    /// Highest use of the disk during the work, and what its result takes.
    disk: (f64, f64),
}

struct Bench {
    session: Session,
}

impl Bench {
    fn run(&mut self, command: Command) -> Result<Reply, stopar_app::Error> {
        self.session.execute(Origin::User, command)
    }

    fn disk(&mut self) -> Result<(f64, f64), Box<dyn Error>> {
        let Reply::Scan(info) = self.run(Command::ScanInfo)? else { unreachable!() };
        Ok((info.disk_peak as f64 / 1e6, info.disk_used as f64 / 1e6))
    }

    fn step(&mut self, command: Command) -> Result<(Sample, Summary), Box<dyn Error>> {
        // Resets the peak below.
        fs::write("/proc/self/clear_refs", "5")?;
        self.run(command)?;
        let wait = Command::WaitJob { time: Duration::from_secs(60) };
        let summary = match self.run(wait)? {
            Reply::Job(JobState::Finished(summary)) => summary,
            other => return Err(format!("{other:?}").into()),
        };
        let status = fs::read_to_string("/proc/self/status")?;
        let peak = status.lines().find_map(|l| l.strip_prefix("VmHWM:")).ok_or("no VmHWM")?;
        let peak = peak.trim().trim_end_matches(" kB").parse::<f64>()? * 1024. / 1e6;
        Ok((Sample { seconds: summary.elapsed.as_secs_f64(), peak, disk: self.disk()? }, summary))
    }

    fn info(&mut self) -> Result<PathsInfo, Box<dyn Error>> {
        match self.run(Command::PathsInfo)? {
            Reply::Paths(Some(info)) => Ok(*info),
            other => Err(format!("{other:?}").into()),
        }
    }
}

fn spread(mut values: Vec<f64>, digits: usize) -> String {
    values.sort_by(f64::total_cmp);
    let (low, middle, high) = (values[0], values[values.len() / 2], values[values.len() - 1]);
    format!("{middle:.digits$} ({low:.digits$}–{high:.digits$})")
}

fn main() -> Result<(), Box<dyn Error>> {
    let paths = std::env::temp_dir().join(format!("stopar-pointer-bench-{}", std::process::id()));
    let kind = ValueKind::Number(Kind::Bytes4);
    let options = |depth, max_offset| Some(PathOptions { depth, max_offset, ..PathOptions::default() });
    let scenarios = [
        ("Automatic", None),
        ("3 offsets up to 400", options(3, 0x400)),
        ("4 offsets up to 400", options(4, 0x400)),
        ("5 offsets up to 1000", options(5, 0x1000)),
        ("7 offsets up to 1000", options(7, 0x1000)),
        ("5 offsets up to 4000", options(5, 0x4000)),
    ];
    let mut found: Vec<Vec<Sample>> = scenarios.iter().map(|_| Vec::new()).collect();
    let mut checked = Vec::new();
    let mut notes = vec![String::new(); scenarios.len()];
    let mut check_note = String::new();
    for _ in 0..RUNS {
        let mut bench = Bench { session: Session::new(Config { paths: paths.clone(), ..Config::default() }) };
        let first = Target::start()?;
        bench.run(Command::Attach { pid: first.child.id() as i32 })?;
        for (i, (_, options)) in scenarios.iter().enumerate() {
            let find = Command::FindPaths {
                addr: first.object,
                kind,
                name: "Value".into(),
                options: options.clone(),
                last: None,
            };
            // Paths from before would count as used space.
            bench.run(Command::ForgetPaths)?;
            let (sample, summary) = bench.step(find)?;
            found[i].push(sample);
            let info = bench.info()?;
            notes[i] = format!("{} | {:?}", info.found, info.limit);
            if i == 0 && check_note.is_empty() {
                println!("{:.2} GB read, {} pointers", summary.stats.bytes_read as f64 / 1e9, info.pointers);
            }
        }
        drop(first);
        let second = Target::start()?;
        bench.run(Command::Attach { pid: second.child.id() as i32 })?;
        let (sample, _) = bench.step(Command::ComparePaths { addr: second.object })?;
        checked.push(sample);
        let info = bench.info()?;
        check_note = format!("{} of {}", info.left, info.found);
        bench.run(Command::ForgetPaths)?;
    }
    fs::remove_dir_all(&paths)?;
    println!("| Work | Paths | Limit | Time, s | Peak RAM, MB | Peak disk, MB | Result on disk, MB |");
    println!("|---|---|---|---|---|---|---|");
    let line = |name: &str, note: &str, samples: &[Sample]| {
        let column = |digits, value: &dyn Fn(&Sample) -> f64| spread(samples.iter().map(value).collect(), digits);
        println!(
            "| {name} | {note} | {} | {} | {} | {} |",
            column(2, &|s| s.seconds),
            column(0, &|s| s.peak),
            column(0, &|s| s.disk.0),
            column(0, &|s| s.disk.1),
        );
    };
    for (((name, _), note), samples) in scenarios.iter().zip(&notes).zip(&found) {
        line(name, note, samples);
    }
    line("Check after a restart", &format!("{check_note} |"), &checked);
    Ok(())
}
