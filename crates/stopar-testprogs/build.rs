//! Sestaví testovací programy. Když překladač chybí, sestavení nespadne: důvod se předá testům
//! a ty se ukážou jako přeskočené.
use std::{env, path::Path, process::Command};

/// Sekce zarovnané jako ve skutečných hrách. Wine je pak nečte přes mmap, ale kopíruje do anonymní
/// paměti, takže v maps nemají jméno souboru.
const ALIGN: &str = "-Wl,--file-alignment,512";

fn main() {
    println!("cargo:rerun-if-changed=c");
    println!("cargo:rerun-if-changed=build.rs");
    let out = env::var("OUT_DIR").unwrap();
    let builds: [(&str, &str, &str, &[&str]); 5] = [
        ("LINUX64", "target64", "target.c", &["gcc", "-m64", "-O1", "-pthread"]),
        ("LINUX32", "target32", "target.c", &["gcc", "-m32", "-O1", "-pthread"]),
        ("WIN64", "target64.exe", "target.c", &["winegcc", "-b", "x86_64-windows", "-mwindows", ALIGN, "-O1"]),
        ("WIN32", "target32.exe", "target.c", &["winegcc", "-b", "i386-windows", "-mwindows", ALIGN, "-O1"]),
        ("LAUNCHER", "GameLauncher.exe", "launcher.c", &["winegcc", "-b", "x86_64-windows", "-mwindows", ALIGN, "-O1"]),
    ];
    // Windows varianty nemají konzoli, stejně jako hry.
    for (key, file, source, cmd) in builds {
        let path = Path::new(&out).join(file);
        let result = Command::new(cmd[0]).args(&cmd[1..]).arg("-o").arg(&path).arg(format!("c/{source}")).output();
        let error = match result {
            Ok(o) if o.status.success() => String::new(),
            Ok(o) => {
                println!("cargo:warning={file}: {}", String::from_utf8_lossy(&o.stderr).replace('\n', " | "));
                format!("{} neumí sestavit {file}", cmd[0])
            }
            Err(e) => format!("{}: {e}", cmd[0]),
        };
        println!("cargo:rustc-env=TP_{key}={}", path.display());
        println!("cargo:rustc-env=TP_{key}_ERROR={error}");
    }
}
