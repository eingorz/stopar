//! Builds the code for games, 64-bit and 32-bit. It uses no library, so the compiler alone is enough for both.
use std::{
    env, fs,
    path::Path,
    process::{Command, exit},
};

fn main() {
    println!("cargo:rerun-if-changed=c");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CC");
    let out = env::var("OUT_DIR").unwrap();
    let compiler = env::var("CC").unwrap_or_else(|_| "cc".into());
    for (bits, processor) in [("64", "x86-64"), ("32", "i686")] {
        let build = |place: &str| -> Result<Vec<u8>, String> {
            let file = Path::new(&out).join(format!("speed{bits}-{place}.elf"));
            let result = Command::new(&compiler)
                .args([&format!("-m{bits}"), &format!("-march={processor}")])
                .args(["-O2", "-std=gnu11", "-Wall", "-Wextra", "-Werror"])
                .args(["-ffreestanding", "-fPIC", "-fvisibility=hidden"])
                // Registers for vectors belong to the function that asks for the time.
                .args(["-mgeneral-regs-only", "-fno-stack-protector", "-fcf-protection=none", "-fno-jump-tables"])
                .args(["-fasynchronous-unwind-tables", "-fno-tree-loop-distribute-patterns"])
                .args(["-nostdlib", "-static", "-no-pie", "-Wl,-T,c/payload.ld", "-Wl,--build-id=none"])
                .args([&format!("-Wl,--defsym=PLACE={place}"), "-Wl,-z,noexecstack", "c/speed.c", "-o"])
                .arg(&file)
                .output()
                .map_err(|e| format!("{compiler}: {e}"))?;
            if !result.status.success() {
                return Err(String::from_utf8_lossy(&result.stderr).into_owned());
            }
            Ok(image(&fs::read(&file).unwrap()).expect("the linker writes ELF"))
        };
        // The same bytes for two places mean that nothing in them is an address.
        let error = match (build("0"), build("0x10000000")) {
            (Ok(code), Ok(elsewhere)) if code == elsewhere => {
                fs::write(Path::new(&out).join(format!("speed{bits}.bin")), code).unwrap();
                continue;
            }
            (Ok(_), Ok(_)) => "the code depends on where it lies, because it contains an address".into(),
            (Err(e), _) | (_, Err(e)) => e,
        };
        eprintln!("A C compiler for x86-64 is needed (GCC). Building the {bits}-bit code for games failed:\n{error}");
        exit(1);
    }
}

/// Content of the first section, which is the only one with code and data.
fn image(elf: &[u8]) -> Option<Vec<u8>> {
    let wide = *elf.get(4)? == 2;
    let number = |at: usize, len: usize| {
        let bytes = elf.get(at..at + len)?;
        Some(bytes.iter().rev().fold(0usize, |value, b| value << 8 | usize::from(*b)))
    };
    let (table, size) = if wide { (number(0x28, 8)?, number(0x3a, 2)?) } else { (number(0x20, 4)?, number(0x2e, 2)?) };
    let header = table + size;
    let (start, len) = if wide {
        (number(header + 24, 8)?, number(header + 32, 8)?)
    } else {
        (number(header + 16, 4)?, number(header + 20, 4)?)
    };
    Some(elf.get(start..start + len)?.to_vec())
}
