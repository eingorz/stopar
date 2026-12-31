//! Which graphics drivers get loaded.
//!
//! GPUI draws with Vulkan, but looks at OpenGL as well, which loads its drivers with a compiler: some 60 MB of
//! memory for nothing. So OpenGL is left out where there is a graphics card with a Vulkan driver, and Stopar
//! starts again with it if that turns out not to work.

use std::{env, fs, os::unix::process::CommandExt, path::Path, process::Command};

/// Where the library that chooses OpenGL drivers looks for them.
const DRIVERS: &str = "__EGL_VENDOR_LIBRARY_FILENAMES";
/// Set for the second attempt.
const WITH_OPENGL: &str = "STOPAR_OPENGL";

/// Must be called before any thread is started.
pub fn prefer_vulkan() {
    if env::var_os(WITH_OPENGL).is_none() && env::var_os(DRIVERS).is_none() && has_vulkan() {
        // SAFETY: there is only one thread, so nobody reads the environment now.
        unsafe { env::set_var(DRIVERS, "/dev/null") };
    }
}

/// Starts Stopar again with OpenGL, if it was left out. Otherwise returns.
pub fn retry_with_opengl() {
    if env::var_os(WITH_OPENGL).is_some() || env::var_os(DRIVERS).is_none_or(|d| d != "/dev/null") {
        return;
    }
    let Ok(program) = env::current_exe() else { return };
    let mut again = Command::new(program);
    let error = again.args(env::args_os().skip(1)).env(WITH_OPENGL, "1").env_remove(DRIVERS).exec();
    eprintln!("stopar: cannot start again with OpenGL: {error}");
}

fn has_vulkan() -> bool {
    let entries = |dir: &str| fs::read_dir(dir).into_iter().flatten().flatten();
    let card = Path::new("/dev/nvidiactl").exists()
        || entries("/sys/class/drm").any(|card| {
            let driver = fs::read_link(card.path().join("device/driver")).unwrap_or_default();
            driver.file_name().is_some_and(|name| ["amdgpu", "i915", "xe"].iter().any(|known| name == *known))
        });
    // "lvp" draws with the processor.
    let driver = |entry: &fs::DirEntry| !entry.file_name().to_string_lossy().starts_with("lvp");
    card && ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"].iter().any(|dir| entries(dir).any(|e| driver(&e)))
}
