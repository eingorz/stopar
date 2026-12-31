//! Testy na skutečných procesech: nativně, ve Wine a v Protonu, 64 i 32bit.
//!
//! Co tu nejde spustit, je ve výpisu jako `ignored` a důvod má v názvu.

mod checks;
mod rig;

use libtest_mimic::{Arguments, Failed, Trial};
use rig::{Kind, Platform};
use std::{env, fs, process::ExitCode, thread};

type Check = fn(Kind) -> Result<(), Failed>;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.get(1).is_some_and(|a| a == "--role") {
        checks::role(&args[2..]);
        return ExitCode::SUCCESS;
    }
    // Osiřelé procesy (Wine, cíl po pádu helperu) připadnou nám, takže je umíme uklidit.
    // SAFETY: mění jen to, komu připadnou osiřelí potomci.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };

    let mut arguments = Arguments::from_args();
    // Každý test má vlastní program, ve kterém jedno vlákno počítá naplno.
    let cpus = thread::available_parallelism().map_or(2, |n| n.get());
    arguments.test_threads.get_or_insert((cpus / 2).max(1));
    if arguments.filter.is_none() && !arguments.list {
        // Prefixy vznikají několik sekund, ať na ně nečeká celá fronta.
        for kind in Kind::all().filter(|k| k.bits == 64 && k.missing().is_none()) {
            thread::spawn(move || rig::prepare(kind));
        }
    }
    let conclusion = libtest_mimic::run(&arguments, trials());
    rig::cleanup();
    conclusion.exit_code()
}

fn trials() -> Vec<Trial> {
    let yama = fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope").unwrap_or_default();
    let yama = (yama.trim() != "1").then(|| "platí jen pro ptrace_scope=1".to_owned());
    let faults = (!cfg!(debug_assertions)).then(|| "jen v debug buildu".to_owned());
    let unshare = (!rig::on_path("unshare")).then(|| "chybí unshare".to_owned());
    let password = env::var_os("STOPAR_TEST_PKEXEC").is_none();
    let password = password.then(|| "potřebuje heslo, STOPAR_TEST_PKEXEC=1".to_owned());

    let mut trials = Vec::new();
    let mut add = |name: String, reason: Option<String>, run: Box<dyn FnOnce() -> Result<(), Failed> + Send>| {
        let name = reason.as_ref().map_or(name.clone(), |r| format!("{name} [{r}]"));
        trials.push(Trial::test(name, run).with_ignored_flag(reason.is_some()));
    };
    for kind in Kind::all() {
        let proton = kind.platform == Platform::Proton;
        let mut each = |name: &str, reason: &Option<String>, check: Check| {
            let reason = kind.missing().or(reason.clone());
            add(format!("{}::{name}", kind.name()), reason, Box::new(move || check(kind)));
        };
        each("access_as_ancestor", &None, checks::access_as_ancestor);
        each("access_as_foreign_process", &yama, checks::access_as_foreign_process);
        each("session_reads_writes_and_lists_modules", &None, checks::session);
        each("watchpoint", &None, checks::watchpoint);
        each("hook_and_revert", &None, checks::hook_and_revert);
        each("kill_helper_with_active_hook", &None, checks::kill_worker);
        each("kill_ui_with_active_hook", &None, checks::kill_ui);
        each("kill_helper_and_watchdog", &None, checks::kill_both);
        if kind.bits == 64 {
            each("hook_with_absolute_jump", &None, checks::hook_far);
        }
        if !proton {
            each("access_in_user_namespace", &unshare, checks::access_in_user_namespace);
        }
        if kind.platform != Platform::Native {
            each("finds_game_behind_launcher", &None, checks::finds_game);
        }
        for stage in checks::STAGES {
            let reason = kind.missing().or(faults.clone());
            add(
                format!("{}::kill_during::{stage}", kind.name()),
                reason,
                Box::new(move || checks::kill_during(kind, stage)),
            );
        }
        if (kind.platform, kind.bits) == (Platform::Native, 64) || (kind.platform, kind.bits) == (Platform::Wine, 32) {
            let reason = kind.missing().or(password.clone());
            add(format!("{}::privileged_helper", kind.name()), reason, Box::new(move || checks::privileged(kind)));
        }
    }
    trials
}
