//! Test programs built in `build.rs`: the path, or the reason why the program is missing. Also the
//! directory for temporary data of tests, see [`run`].

pub mod run;

pub type Program = Result<&'static str, &'static str>;

macro_rules! program {
    ($(#[$attr:meta])* $name:ident, $key:literal) => {
        $(#[$attr])*
        pub fn $name() -> Program {
            let error = env!(concat!("TP_", $key, "_ERROR"));
            if error.is_empty() { Ok(env!(concat!("TP_", $key))) } else { Err(error) }
        }
    };
}

program!(linux64, "LINUX64");
program!(linux32, "LINUX32");
program!(win64, "WIN64");
program!(win32, "WIN32");
program!(launcher, "LAUNCHER");
program!(
    /// The same as [`win32`], but it does not say that its data cannot run.
    old32,
    "OLD32"
);
program!(late_linux64, "LATE_LINUX64");
program!(late_linux32, "LATE_LINUX32");
program!(late_win64, "LATE_WIN64");
program!(late_win32, "LATE_WIN32");
