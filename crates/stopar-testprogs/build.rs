//! Builds the test programs. A missing compiler does not fail the build: the reason is passed to the
//! tests, which then show up as skipped.
use std::{env, fs, path::Path, process::Command};

/// Sections aligned as in real games. Wine then does not mmap them but copies them to anonymous
/// memory, so they have no file name in maps.
const ALIGN: &str = "-Wl,--file-alignment,512";

/// Games from before Windows XP SP2 do not say that they can do with data that cannot run, and then Windows and Wine let
/// all memory of a 32-bit program run. The linker always says it, so the flag is taken out of the finished file.
fn without_nx(file: &Path) -> std::io::Result<()> {
    const NX_COMPAT: u16 = 0x100;
    let mut bytes = fs::read(file)?;
    let header = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
    let at = header + 24 + 70;
    let flags = u16::from_le_bytes([bytes[at], bytes[at + 1]]) & !NX_COMPAT;
    bytes[at..at + 2].copy_from_slice(&flags.to_le_bytes());
    fs::write(file, bytes)
}

fn main() {
    println!("cargo:rerun-if-changed=c");
    println!("cargo:rerun-if-changed=build.rs");
    let out = env::var("OUT_DIR").unwrap();
    let builds: [(&str, &str, &str, &[&str]); 10] = [
        ("LINUX64", "target64", "target.c", &["gcc", "-m64", "-O1", "-pthread", "-fexceptions"]),
        ("LINUX32", "target32", "target.c", &["gcc", "-m32", "-O1", "-pthread", "-fexceptions"]),
        ("WIN64", "target64.exe", "target.c", &["winegcc", "-b", "x86_64-windows", "-mwindows", ALIGN, "-O1"]),
        ("WIN32", "target32.exe", "target.c", &["winegcc", "-b", "i386-windows", "-mwindows", ALIGN, "-O1"]),
        ("LAUNCHER", "GameLauncher.exe", "launcher.c", &["winegcc", "-b", "x86_64-windows", "-mwindows", ALIGN, "-O1"]),
        ("OLD32", "old32.exe", "target.c", &["winegcc", "-b", "i386-windows", "-mwindows", ALIGN, "-O1"]),
        ("LATE_LINUX64", "late64.so", "late.c", &["gcc", "-m64", "-O1", "-shared", "-fPIC"]),
        ("LATE_LINUX32", "late32.so", "late.c", &["gcc", "-m32", "-O1", "-shared", "-fPIC"]),
        ("LATE_WIN64", "late64.dll", "late.c", &["winegcc", "-b", "x86_64-windows", "-shared", ALIGN, "-O1"]),
        ("LATE_WIN32", "late32.dll", "late.c", &["winegcc", "-b", "i386-windows", "-shared", ALIGN, "-O1"]),
    ];
    // The Windows variants have no console, like games.
    for (key, file, source, cmd) in builds {
        let path = Path::new(&out).join(file);
        let result = Command::new(cmd[0]).args(&cmd[1..]).arg("-o").arg(&path).arg(format!("c/{source}")).output();
        let error = match result {
            Ok(o) if o.status.success() && key == "OLD32" => {
                without_nx(&path).map_or_else(|e| format!("{file}: {e}"), |()| String::new())
            }
            Ok(o) if o.status.success() => String::new(),
            Ok(o) => {
                println!("cargo:warning={file}: {}", String::from_utf8_lossy(&o.stderr).replace('\n', " | "));
                format!("{} cannot build {file}", cmd[0])
            }
            Err(e) => format!("{}: {e}", cmd[0]),
        };
        println!("cargo:rustc-env=TP_{key}={}", path.display());
        println!("cargo:rustc-env=TP_{key}_ERROR={error}");
    }
}
