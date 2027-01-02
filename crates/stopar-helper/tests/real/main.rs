//! Tests on real processes: native, in Wine and in Proton, 64-bit and 32-bit.
//!
//! What cannot run here is listed as `ignored`, with the reason in its name.

mod agent;
mod checks;
mod lua;
mod pointers;
mod rig;
mod root;
mod scan;
mod script;
mod speed;
mod table;
mod watch;

use libtest_mimic::{Arguments, Failed, Trial};
use rig::{Kind, Platform};
use std::{
    env, fs,
    process::{Command, ExitCode, Stdio},
    thread,
};
use stopar_target::watch as watchpoint;

type Check = fn(Kind) -> Result<(), Failed>;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.get(1).is_some_and(|a| a == "--role") {
        checks::role(&args[2..]);
        return ExitCode::SUCCESS;
    }
    // Orphaned processes (Wine, the target after a crash of the helper) become ours, so we can clean them up.
    // SAFETY: changes only who inherits orphaned descendants.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };

    let mut arguments = Arguments::from_args();
    // Each test has its own program with one thread that computes at full speed.
    let cpus = thread::available_parallelism().map_or(2, |n| n.get());
    arguments.test_threads.get_or_insert((cpus / 2).max(1));
    if arguments.filter.is_none() && !arguments.list {
        // Prefixes take several seconds to create; the whole queue should not wait for them.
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
    let yama = (yama.trim() != "1").then(|| "only for ptrace_scope=1".to_owned());
    let faults = (!cfg!(debug_assertions)).then(|| "only in a debug build".to_owned());
    // Some distributions restrict user namespaces or perf events even for one's own processes.
    let namespace =
        || Command::new("unshare").args(["--user", "--map-current-user", "true"]).stderr(Stdio::null()).status();
    let unshare = (!namespace().is_ok_and(|s| s.success())).then(|| "user namespaces are not available".to_owned());
    let perf = watchpoint::check().err().map(|e| format!("no watchpoints: {e}"));
    let password = env::var_os("STOPAR_TEST_PKEXEC").is_none();
    let password = password.then(|| "needs a password, STOPAR_TEST_PKEXEC=1".to_owned());

    let root_namespace = root::missing();
    let sandbox = lua::missing();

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
        each("watchpoint", &perf, checks::watchpoint);
        each("allocations_are_safe_and_can_be_freed", &None, checks::allocations);
        each("hook_and_revert", &None, checks::hook_and_revert);
        each("kill_helper_with_active_hook", &None, checks::kill_worker);
        each("kill_ui_with_active_hook", &None, checks::kill_ui);
        each("kill_helper_and_watchdog", &None, checks::kill_both);
        each("an_interrupted_sleep_is_noticed", &None, checks::interrupted_sleep);
        each("scan_finds_every_type", &None, scan::finds_every_type);
        each("scan_follows_a_value", &None, scan::follows_a_value);
        each("scan_hides_self_changing_values", &None, scan::hides_self_changing);
        each("scan_compares_snapshot_groups", &None, scan::compares_snapshots);
        each("table_find_freeze_save_and_open", &None, table::find_freeze_save_and_open);
        each("table_pointers_groups_and_errors", &None, table::pointers_groups_and_errors);
        each("table_killed_releases_frozen_values", &None, table::killed_releases_frozen_values);
        each("pointers_last_after_restarts", &None, pointers::last_after_restarts);
        each("pointers_leave_out_the_system", &None, pointers::leave_out_the_system);
        each("worker_describes_and_attaches", &None, table::worker_describes_and_attaches);
        each("watch_finds_instructions", &perf, watch::finds_instructions);
        each("watch_survives_a_flood", &perf, watch::survives_a_flood);
        each("watch_killed_leaves_nothing", &perf, watch::killed_leaves_nothing);
        each("watch_ends_with_the_game", &perf, watch::ends_with_the_game);
        each("watch_narrows_the_pointer_scan", &perf, watch::narrows_the_pointer_scan);
        each("memory_shows_code_and_bytes", &None, watch::shows_memory);
        each("memory_changes_code", if proton { &None } else { &unshare }, watch::changes_code);
        let foreign = if proton { &None } else { &unshare };
        each("many_helpers_one_after_another", foreign, checks::many_helpers);
        each("script_from_an_instruction", foreign, script::from_an_instruction);
        each("script_all_or_nothing", foreign, script::all_or_nothing);
        each("script_from_a_table_after_a_restart", foreign, script::from_a_table);
        each("script_killed_at_any_moment", foreign, script::killed_at_any_moment);
        each("script_half_taken_back_keeps_its_memory", foreign, script::half_taken_back);
        each("speed_left_in_a_game_is_checked", foreign, speed::left_is_checked);
        each("speed_is_as_set_and_goes_away", foreign, speed::is_as_set);
        each("speed_changes_from_many_threads", foreign, speed::changes_from_many_threads);
        each("speed_with_scripts", foreign, speed::with_scripts);
        each("speed_killed_at_any_moment", foreign, speed::killed_at_any_moment);
        each("speed_of_a_silent_program", foreign, speed::of_a_silent_program);
        let with_lua = &foreign.clone().or(sandbox.clone());
        each("lua_reads_writes_and_finds", with_lua, lua::reads_writes_and_finds);
        each("lua_works_with_the_table", with_lua, lua::works_with_the_table);
        each("lua_turns_scripts_on", with_lua, lua::turns_scripts_on);
        each("lua_writes_to_memory_of_scripts", with_lua, lua::writes_to_memory_of_scripts);
        if kind.platform != Platform::Native {
            each("lua_writes_values_but_no_code", with_lua, lua::writes_values_but_no_code);
        }
        if kind.platform != Platform::Native && kind.bits == 32 {
            each("lua_writes_values_of_an_old_game", with_lua, lua::writes_values_of_an_old_game);
            each("lua_and_modules_that_make_code", with_lua, lua::modules_that_make_code);
            each("agent_lua_writes_values_of_an_old_game", with_lua, agent::writes_values_of_an_old_game);
        }
        each("lua_has_a_menu_keys_and_links", with_lua, lua::has_a_menu_keys_and_links);
        each("lua_searches_do_not_hold_the_user", with_lua, lua::searches_do_not_hold_the_user);
        each("lua_leaves_names_alone", with_lua, lua::leaves_names_alone);
        each("lua_keeps_to_the_question", with_lua, lua::keeps_to_the_question);
        each("lua_changes_the_speed", with_lua, lua::changes_the_speed);
        each("lua_asks_first", with_lua, lua::asks_first);
        each("lua_can_be_stopped", with_lua, lua::can_be_stopped);
        each("lua_killed_leaves_nothing", with_lua, lua::killed_leaves_nothing);
        each("agent_finds_and_changes_a_value", &None, agent::finds_and_changes_a_value);
        each("agent_searches_with_the_player", &None, agent::searches_with_the_player);
        each("agent_changes_code_only_after_consent", foreign, agent::changes_code);
        each("agent_goes_from_a_value_to_its_code", &perf, agent::finds_code);
        each("agent_keeps_pointers_over_a_restart", &None, agent::keeps_pointers);
        each("agent_and_window_killed", foreign, agent::killed);
        each("agent_works_in_a_library_loaded_later", &None, agent::library_loaded_later);
        each("agent_script_examples", foreign, agent::examples_of_scripts);
        each("agent_lua_examples", with_lua, agent::examples_of_lua);
        each("agent_lua_runs_only_after_consent", with_lua, agent::lua_needs_consent);
        each("agent_lua_keeps_to_itself", with_lua, agent::lua_keeps_to_itself);
        each("agent_puts_its_script_right", with_lua, agent::puts_its_script_right);
        each("agent_lua_errors_come_by_themselves", with_lua, agent::lua_errors_come_by_themselves);
        each("agent_lua_ends_with_the_game", with_lua, agent::lua_ends_with_the_game);
        each("agent_scripts_last_in_the_file", with_lua, agent::scripts_last_in_the_file);
        each("agent_lua_leaves_the_user_alone", with_lua, agent::lua_leaves_the_user_alone);
        each("agent_lua_ends_the_consent_of_the_user", with_lua, agent::lua_ends_the_consent_of_the_user);
        each("agent_lua_takes_its_names_along", with_lua, agent::lua_takes_its_names_along);
        each("agent_lua_ends_with_the_helper", with_lua, agent::lua_ends_with_the_helper);
        each("agent_script_from_a_value", &foreign.clone().or(perf.clone()), agent::writes_a_script);
        if (kind.platform, kind.bits) == (Platform::Native, 64) {
            each("watch_many_threads", &perf, watch::many_threads);
            each("scan_killed_leaves_no_files", &None, scan::killed_leaves_no_files);
        }
        if kind.bits == 64 {
            each("hook_with_absolute_jump", &None, checks::hook_far);
        }
        if (kind.platform, kind.bits) == (Platform::Wine, 32) {
            each("allocation_in_a_sleeping_program", &None, checks::sleeping_program);
        }
        if !proton {
            each("access_in_user_namespace", &unshare, checks::access_in_user_namespace);
        }
        if !proton {
            each("root_helper_works_and_gives_up_root", &root_namespace, root::works_and_gives_up_root);
        }
        if kind.platform == Platform::Native {
            each("root_helper_refuses_protected_processes", &root_namespace, root::refuses_protected_processes);
            each("speed_and_unusual_waits", foreign, speed::unusual_waits);
            each("refuses_disabled_dumps", &None, checks::refuses_disabled_dumps);
            each("restart_with_active_hook", &None, checks::restart_with_active_hook);
            each("revert_under_a_busy_thread", &None, checks::revert_under_a_busy_thread);
            each("crash_with_ignored_sigchld", &unshare, checks::crash_with_ignored_sigchld);
        }
        if kind.platform != Platform::Native {
            each("finds_game_behind_launcher", &None, checks::finds_game);
        }
        let wine32 = kind.platform == Platform::Wine && kind.bits == 32;
        for stage in checks::STAGES.into_iter().chain(checks::WINE_STAGES.into_iter().filter(|_| wine32)) {
            let other = checks::WINE_STAGES.contains(&stage).then(|| unshare.clone()).flatten();
            let reason = kind.missing().or(faults.clone()).or(other);
            add(
                format!("{}::kill_during::{stage}", kind.name()),
                reason,
                Box::new(move || checks::kill_during(kind, stage)),
            );
        }
        for stage in checks::WINE_STAGES.into_iter().filter(|_| wine32) {
            let reason = kind.missing().or(faults.clone()).or(unshare.clone());
            let run = Box::new(move || checks::kill_during_sleep(kind, stage));
            add(format!("{}::kill_in_sleep_during::{stage}", kind.name()), reason, run);
        }
        if (kind.platform, kind.bits) == (Platform::Native, 64) || (kind.platform, kind.bits) == (Platform::Wine, 32) {
            let reason = kind.missing().or(password.clone());
            add(format!("{}::privileged_helper", kind.name()), reason, Box::new(move || root::with_password(kind)));
        }
    }
    trials
}
