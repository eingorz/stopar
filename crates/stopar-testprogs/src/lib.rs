//! Test programs built in `build.rs`: the path, or the reason why the program is missing. Also the
//! directory for temporary data of tests, see [`run`].

pub mod run;

pub type Program = Result<&'static str, &'static str>;

macro_rules! program {
    ($name:ident, $key:literal) => {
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
