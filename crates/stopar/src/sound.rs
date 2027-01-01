//! Short sounds that the player hears in the game: after each round of a search, and at its end. They are made here and
//! played by whatever program for that the system has, so no library is needed. None of them takes the focus.

use std::{
    f32::consts::TAU,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        OnceLock,
        mpsc::{Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    Round,
    End,
}

/// Programs that play a file, with what they need besides it.
const PLAYERS: [(&str, &[&str]); 3] = [("pw-play", &[]), ("paplay", &[]), ("aplay", &["-q"])];
const RATE: u32 = 48_000;
/// A program that plays longer than that hangs. The sounds take less than half a second.
const LONGEST: Duration = Duration::from_secs(3);

fn player() -> Option<(PathBuf, &'static [&'static str])> {
    let path = std::env::var_os("PATH")?;
    let runs = |file: &Path| fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    PLAYERS.iter().find_map(|(name, args)| {
        let found = std::env::split_paths(&path).map(|dir| dir.join(name)).find(|file| runs(file))?;
        Some((found, *args))
    })
}

/// Whether the system can play them.
pub fn is_available() -> bool {
    player().is_some()
}

/// A tone for each frequency, one after another, as a WAV file.
fn wave(tones: &[(f32, f32)]) -> Vec<u8> {
    let mut samples: Vec<i16> = Vec::new();
    for (frequency, seconds) in tones {
        let count = (seconds * RATE as f32) as usize;
        for i in 0..count {
            let at = i as f32 / RATE as f32;
            // Without a soft beginning and end it would crack.
            let edge = (at.min(seconds - at) / 0.008).clamp(0., 1.);
            samples.push(((at * frequency * TAU).sin() * edge * 0.25 * f32::from(i16::MAX)) as i16);
        }
    }
    let size = samples.len() as u32 * 2;
    let mut out = Vec::with_capacity(size as usize + 44);
    out.extend(b"RIFF");
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    // Numbers, one channel.
    out.extend([1u16, 1].iter().flat_map(|n| n.to_le_bytes()));
    out.extend([RATE, RATE * 2].iter().flat_map(|n| n.to_le_bytes()));
    out.extend([2u16, 16].iter().flat_map(|n| n.to_le_bytes()));
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    out.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    out
}

impl Sound {
    fn wave(self) -> Vec<u8> {
        match self {
            Sound::Round => wave(&[(880., 0.09)]),
            Sound::End => wave(&[(660., 0.12), (880., 0.12), (1320., 0.22)]),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Sound::Round => "round.wav",
            Sound::End => "end.wav",
        }
    }

    /// Where the player finds it, and how to run that.
    fn command(self) -> Option<Command> {
        let (program, args) = player()?;
        // Next to the socket, where only the user can write.
        let file = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("stopar").join(self.name());
        let wave = self.wave();
        if fs::metadata(&file).map_or(true, |m| m.len() != wave.len() as u64) {
            fs::write(&file, &wave).ok()?;
        }
        let mut command = Command::new(program);
        command.args(args).arg(&file);
        Some(command)
    }

    /// Plays it without waiting for the end. A failure is silent as well.
    pub fn play(self) {
        static SPEAKER: OnceLock<Speaker> = OnceLock::new();
        SPEAKER.get_or_init(|| Speaker::start(Sound::command, LONGEST)).play(self);
    }
}

/// Plays one sound at a time. A newer one takes the place of that before.
struct Speaker(Sender<Sound>);

impl Speaker {
    fn start(command: impl Fn(Sound) -> Option<Command> + Send + 'static, longest: Duration) -> Self {
        let (sender, sounds) = channel();
        let play = move || {
            let mut next = sounds.recv().ok();
            while let Some(sound) = next.take() {
                let program = command(sound).and_then(|mut command| {
                    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()
                });
                if let Some(mut program) = program {
                    let since = Instant::now();
                    while next.is_none() && since.elapsed() < longest && matches!(program.try_wait(), Ok(None)) {
                        next = sounds.recv_timeout(Duration::from_millis(20)).ok();
                    }
                    // Nothing happens to one that has ended.
                    let _ = program.kill();
                    let _ = program.wait();
                }
                // Of more that came together only the last one is worth hearing.
                next = sounds.try_iter().last().or(next).or_else(|| sounds.recv().ok());
            }
        };
        let _ = thread::Builder::new().name("sound".into()).spawn(play);
        Self(sender)
    }

    fn play(&self, sound: Sound) {
        let _ = self.0.send(sound);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounds_are_short_and_different() {
        let (round, end) = (Sound::Round.wave(), Sound::End.wave());
        for wave in [&round, &end] {
            assert_eq!((&wave[..4], &wave[8..16]), (&b"RIFF"[..], &b"WAVEfmt "[..]));
            assert_eq!(u32::from_le_bytes(wave[40..44].try_into().unwrap()) as usize, wave.len() - 44);
            // Less than half a second.
            assert!(wave.len() < 48_000);
        }
        assert!(end.len() > 3 * round.len());
    }

    /// Players that never end, as when the sound server does not answer.
    #[test]
    fn players_that_hang_do_not_pile_up() {
        let runs = |seconds: &str| {
            let all = fs::read_dir("/proc").unwrap().flatten();
            let wanted = format!("sleep\0{seconds}\0");
            all.filter(|p| fs::read(p.path().join("cmdline")).is_ok_and(|c| c == wanted.as_bytes())).count()
        };
        // A number that nobody else would sleep for.
        let seconds = format!("{}.25", 100_000 + std::process::id());
        let hang = seconds.clone();
        let command = move |_| {
            let mut command = Command::new("sleep");
            command.arg(&hang);
            Some(command)
        };
        let speaker = Speaker::start(command, Duration::from_millis(600));
        let mut most = 0;
        for _ in 0..8 {
            speaker.play(Sound::Round);
            thread::sleep(Duration::from_millis(50));
            most = most.max(runs(&seconds));
        }
        assert_eq!(most, 1);
        thread::sleep(Duration::from_millis(1000));
        assert_eq!(runs(&seconds), 0, "it is ended after a while");
        // And the next one is heard.
        speaker.play(Sound::End);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(runs(&seconds), 1);
        drop(speaker);
    }
}
