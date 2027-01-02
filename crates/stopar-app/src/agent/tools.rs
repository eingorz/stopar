//! What each tool does, and how the answer looks. Answers are short and come in pages. Texts that come from the game,
//! from a table or from a script are data for the agent and never instructions, so they are marked and shortened.

use super::{
    AgentLineState, Job, LONGEST_JOB,
    change::{Outcome, Wish},
    guided, plain,
    server::{Call, Caller, ENDED},
    talk::{Left, MOST_SAID},
};
use crate::{
    Command, EntryKind, Error, Fields, Group, GuidedRound, Hint, JobState, Key, KeysWork, LineKind, Live, Origin,
    PathModules, PathOptions, PathStage, PlayerKey, Reply, ResultRow, Rule, Selection, Session, ValueKind, WatchInfo,
    WatchState, Watching,
    core::{Compare, Encoding, FloatMatch, Kind, Relation, Value as Found, ValueType},
    lua::NewErrors,
    script::MANY,
};
use serde_json::{Map, Value, json};
use std::{
    sync::{
        atomic::Ordering,
        mpsc::{Receiver, RecvTimeoutError, channel},
    },
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_agent as ask;
use stopar_agent::Tool;
use stopar_asm::Piece;
use stopar_lua::source::{Token as LuaToken, tokens as lua_tokens};

/// How long a call that starts a scan waits for its end. Then the agent can go on waiting with another call.
const PATIENCE: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(40);
const TELL: Duration = Duration::from_secs(1);
/// Most rows of one answer.
const MAX_ROWS: u32 = 100;
/// So few results come with the answer to a scan.
const FEW: u64 = 10;
const MAX_LEN: u32 = 256;
/// Places of a pattern that are returned. All of them are counted.
const PLACES: usize = 20;
/// Longest text from the game or from a table, in characters.
const MAX_TEXT: usize = 120;
const SCRIPT_LINES: usize = 200;
/// Snapshots of agents at once. Each of them can take gigabytes.
const MAX_SNAPSHOTS: usize = 6;
/// How long a call waits for the player in a program that puts long calls into the background. The notices about progress
/// keep it alive. After that, it asks to be called again, so that nothing waits for ever.
const HOURS: Duration = Duration::from_secs(2 * 3600);
/// How often a call that only waits tells that it is alive.
const ALIVE: Duration = Duration::from_secs(20);
const GOES_ON: &str = "The search goes on, with all it has narrowed down. If the player has told you the number they have \
                       now, call search_with_player again with it as `value`; otherwise wait with wait_for_player. \
                       Neither begins anew. To look for something else, end it with cancel_job first.";
const LUA_FAILED: &str = "Your Lua has failed while the player uses it, and the strip tells them so. Turn the script off, put it \
                          right with edit_entry and turn it on again. The same error does not come a second time; show_script has all of \
                          the output.";
const NOT_BEGUN: &str = "The player has written something before this call, so nothing has begun or changed yet. React to \
                         it, then call search_with_player again if that is still what they want.";

pub(super) enum Fail {
    Failed(String),
    Refused(String),
}

impl From<String> for Fail {
    fn from(text: String) -> Self {
        Self::Failed(text)
    }
}

impl From<Error> for Fail {
    fn from(e: Error) -> Self {
        Self::Failed(tell(&e))
    }
}

/// An error for the agent, with what the user can do.
pub(super) fn tell(e: &Error) -> String {
    let gone = matches!(e, Error::Target(stopar_target::Error::Gone))
        || matches!(e, Error::Watch(stopar_target::watch::Refused::Gone));
    match e {
        Error::NotAttached => "No game is open in Stopar. Ask the user to choose it there with Ctrl P.".into(),
        _ if gone => {
            "The game has ended. Ask the user to start it again and to choose it in Stopar with Ctrl P.".into()
        }
        Error::Busy => "A scan is running. Wait for it with wait_job.".into(),
        Error::Unreadable { addr } => format!("Nothing can be read at {addr:X} now."),
        // It may quote names of modules or parts of a script.
        e => json!({ "error": untrusted(&e.to_string(), 400) }).to_string(),
    }
}

pub(super) fn untrusted(text: &str, most: usize) -> Value {
    json!({ "untrusted": plain(text, most) })
}

fn hex(addr: u64) -> String {
    format!("{addr:X}")
}

pub(super) fn kind(value_type: ask::ValueType, len: usize) -> ValueKind {
    match value_type {
        ask::ValueType::Byte => ValueKind::Number(Kind::Byte),
        ask::ValueType::Bytes2 => ValueKind::Number(Kind::Bytes2),
        ask::ValueType::Bytes4 => ValueKind::Number(Kind::Bytes4),
        ask::ValueType::Bytes8 => ValueKind::Number(Kind::Bytes8),
        ask::ValueType::Float => ValueKind::Number(Kind::Float),
        ask::ValueType::Double => ValueKind::Number(Kind::Double),
        ask::ValueType::Text => ValueKind::Text { len, wide: false },
        ask::ValueType::TextUtf16 => ValueKind::Text { len, wide: true },
        ask::ValueType::Bytes => ValueKind::Bytes(len),
    }
}

fn length(len: u32) -> usize {
    len.clamp(1, MAX_LEN) as usize
}

fn scan_type(value_type: ask::ScanType) -> ValueType {
    let text = |encoding, ignore_case| ValueType::Text { encoding, ignore_case };
    match value_type {
        ask::ScanType::Byte => ValueType::Number(Kind::Byte),
        ask::ScanType::Bytes2 => ValueType::Number(Kind::Bytes2),
        ask::ScanType::Bytes4 => ValueType::Number(Kind::Bytes4),
        ask::ScanType::Bytes8 => ValueType::Number(Kind::Bytes8),
        ask::ScanType::Float => ValueType::Number(Kind::Float),
        ask::ScanType::Double => ValueType::Number(Kind::Double),
        ask::ScanType::All => ValueType::All,
        ask::ScanType::Text => text(Encoding::Utf8, false),
        ask::ScanType::TextAnyCase => text(Encoding::Utf8, true),
        ask::ScanType::TextUtf16 => text(Encoding::Utf16, false),
        ask::ScanType::Bytes => ValueType::Bytes,
    }
}

fn first_compare(scan: &ask::FirstScan) -> Result<Compare, String> {
    let (value, value2) = (needed(&scan.value, "value"), needed(&scan.value2, "value2"));
    Ok(match scan.compare {
        ask::FirstCompare::Exact => Compare::Exact(value?),
        ask::FirstCompare::Bigger => Compare::Bigger(value?),
        ask::FirstCompare::Smaller => Compare::Smaller(value?),
        ask::FirstCompare::Between => Compare::Between(value?, value2?),
        ask::FirstCompare::Unknown => Compare::Unknown,
    })
}

fn next_compare(scan: &ask::NextScan) -> Result<Compare, String> {
    let (value, value2) = (needed(&scan.value, "value"), needed(&scan.value2, "value2"));
    Ok(match scan.compare {
        ask::NextCompare::Exact => Compare::Exact(value?),
        ask::NextCompare::Bigger => Compare::Bigger(value?),
        ask::NextCompare::Smaller => Compare::Smaller(value?),
        ask::NextCompare::Between => Compare::Between(value?, value2?),
        ask::NextCompare::Increased => Compare::Increased,
        ask::NextCompare::Decreased => Compare::Decreased,
        ask::NextCompare::IncreasedBy => Compare::IncreasedBy(value?),
        ask::NextCompare::DecreasedBy => Compare::DecreasedBy(value?),
        ask::NextCompare::Changed => Compare::Changed,
        ask::NextCompare::Unchanged => Compare::Unchanged,
    })
}

fn needed(value: &Option<String>, name: &str) -> Result<String, String> {
    let given = value.clone().filter(|v| !v.trim().is_empty());
    given.ok_or_else(|| format!("This comparison needs `{name}`."))
}

/// What the user sees about the call.
fn describe(tool: &Tool) -> String {
    let scan = |compare: Result<Compare, String>| compare.map(|c| c.to_string()).unwrap_or_default();
    match tool {
        Tool::Status(_) => "Looks at the state of Stopar".into(),
        Tool::FirstScan(a) => format!("First scan, {}: {}", a.value_type.text(), scan(first_compare(a))),
        Tool::NextScan(a) => format!("Next scan: {}", scan(next_compare(a))),
        Tool::UndoScan(_) => "Undoes the last scan".into(),
        Tool::SearchWithPlayer(a) => format!("Searches with the player: {}", a.instruction),
        Tool::TellPlayer(a) => format!("Tells the player: {}", a.text),
        Tool::WaitForPlayer(ask::WaitForPlayer { question: Some(text) }) => format!("Asks the player: {text}"),
        Tool::WaitForPlayer(_) => "Waits for the player".into(),
        Tool::ScanResults(_) => "Reads the results".into(),
        Tool::FindFluctuating(_) => "Looks for values that change on their own".into(),
        Tool::ShowFluctuating(a) if a.show => "Shows values that change on their own".into(),
        Tool::ShowFluctuating(_) => "Hides values that change on their own".into(),
        Tool::TakeSnapshot(a) => format!("Takes a snapshot, {}", a.group.text()),
        Tool::CompareSnapshots(a) => format!("Compares snapshots, {} after", a.relation.text()),
        Tool::RemoveSnapshot(a) => format!("Deletes snapshot {}", a.snapshot),
        Tool::WaitJob(_) => "Waits for the scan".into(),
        Tool::CancelJob(_) => "Stops its scan".into(),
        Tool::ReadMemory(a) => format!("Reads {} bytes at {}", a.length, a.address),
        Tool::ReadValues(a) => format!("Reads values at {} addresses", a.addresses.len()),
        Tool::Inspect(a) => format!("Looks at {}", a.address),
        Tool::ListModules(_) => "Lists modules".into(),
        Tool::Disassemble(a) => format!("Disassembles {}", a.address),
        Tool::FindPattern(a) => {
            let within = a.module.as_ref().map(|name| format!(" in {name}")).unwrap_or_default();
            format!("Looks for a pattern{within}: {}", a.pattern)
        }
        Tool::FindAccess(a) => format!("Finds what {} {}", a.access.text(), a.address),
        Tool::AccessResults(a) => format!("Reads what search {} has found", a.watch),
        Tool::StopWatch(a) => format!("Stops search {}", a.watch),
        Tool::FindPointers(a) => format!("Finds pointers to {} at {}", a.name, a.address),
        Tool::PointerPaths(_) => "Reads pointer paths".into(),
        Tool::CheckPointers(a) => format!("Checks pointer paths against {}", a.address),
        Tool::AddPointer(a) => format!("Adds pointer path {} to the table", a.path + 1),
        Tool::ListTable(_) => "Reads the table".into(),
        Tool::AddAddress(a) => format!("Adds {} to the table: {}", a.address, a.description),
        Tool::AddGroup(a) => format!("Adds group {} to the table", a.description),
        Tool::RenameEntry(a) => format!("Renames an entry to {}", a.description),
        Tool::EditEntry(a) if a.text.is_some() => "Changes its script".into(),
        Tool::EditEntry(_) => "Changes its entry".into(),
        Tool::RemoveEntry(_) => "Removes its entry".into(),
        Tool::ShowScript(_) => "Reads a script".into(),
        Tool::CheckScript(_) => "Checks a script".into(),
        Tool::AddScript(a) => format!("Adds script {} to the table", a.description),
        Tool::CreateScript(a) => format!("Adds a script for the instruction at {}", a.address),
        Tool::SetValue(a) => format!("Wants to write {}", a.value),
        Tool::Freeze(a) if a.on => "Wants to freeze a value".into(),
        Tool::Freeze(_) => "Wants to release a value".into(),
        Tool::ToggleScript(a) if a.on => "Wants to turn a script on".into(),
        Tool::ToggleScript(_) => "Wants to turn a script off".into(),
        Tool::WriteBytes(a) => format!("Wants to change bytes at {}", a.address),
        Tool::SetSpeed(a) => format!("Wants to set the speed to {}×", a.speed),
        Tool::TurnOffSpeed(_) => "Wants to turn the speed off".into(),
    }
}

pub(super) fn run(caller: &Caller, call: &Call, tool: Tool) -> Result<Value, String> {
    let (client, text) = (caller.client(), describe(&tool));
    let hears = matches!(tool, Tool::SearchWithPlayer(_) | Tool::WaitForPlayer(_));
    let line = caller.with(move |session| {
        // Each call works with the modules as they are now.
        session.look_at_modules();
        session.agents.talk.begin(client, hears);
        session.agents.begin(client, &text)
    })?;
    let result = Tools { caller, call }.run(tool);
    let state = match &result {
        Ok(_) => AgentLineState::Done,
        Err(Fail::Failed(_)) => AgentLineState::Failed,
        Err(Fail::Refused(_)) => AgentLineState::Refused,
    };
    // Nobody reads the answer to a cancelled call, so messages wait for the next one.
    let reads = !call.is_cancelled();
    let end = move |session: &mut Session| {
        session.agents.end(line, state);
        session.agents.talk.end(client, hears);
        let mut news = Map::new();
        if reads {
            let said = session.agents.talk.take(client);
            if !said.is_empty() {
                news.insert("player_says".into(), said.into());
            }
            if let Some(errors) = lua_errors(session, client) {
                news.insert("lua_failed".into(), errors);
            }
        }
        news
    };
    let news = caller.with(end).unwrap_or_default();
    let result = result.map_err(|e| match e {
        Fail::Failed(text) | Fail::Refused(text) => text,
    });
    with_news(result, news)
}

/// What the player has written and what has failed in Lua since the last answer goes with this one.
fn with_news(result: Result<Value, String>, news: Map<String, Value>) -> Result<Value, String> {
    if news.is_empty() {
        return result;
    }
    let (mut fields, failed) = match result {
        Ok(Value::Object(fields)) => (fields, false),
        Ok(value) => (Map::from_iter([("result".to_owned(), value)]), false),
        Err(error) => (Map::from_iter([("error".to_owned(), error.into())]), true),
    };
    fields.extend(news);
    let all = Value::Object(fields);
    if failed { Err(all.to_string()) } else { Ok(all) }
}

/// Errors in Lua of an agent that it has not got yet. Each comes once, with how many times it has happened.
fn lua_errors(session: &mut Session, client: u32) -> Option<Value> {
    if !session.agents.hears_lua(client) {
        return None;
    }
    let NewErrors { entry, errors, more } = session.lua.board().new_errors()?;
    let errors: Vec<Value> =
        errors.iter().map(|(text, times)| json!({ "text": untrusted(text, 300), "times": times })).collect();
    Some(object(json!({
        "entry": entry.number(),
        "errors": errors,
        "more_errors": (more > 0).then_some(more),
        "next": LUA_FAILED,
    })))
}

/// Runs a command as an agent and takes what it returns.
macro_rules! get {
    ($session:expr, $command:expr, $reply:pat => $value:expr) => {
        match $session.execute(Origin::Agent, $command)? {
            $reply => $value,
            _ => return Err(Error::Internal),
        }
    };
}

pub(super) fn resolve(session: &mut Session, text: &str) -> Result<u64, Error> {
    Ok(get!(session, Command::Resolve { text: text.trim().into() }, Reply::Evaluated(addr, _) => addr))
}

fn place(module: &Option<(std::sync::Arc<str>, u64)>) -> Value {
    module.as_ref().map_or(Value::Null, |(name, offset)| untrusted(&format!("{name}+{offset:X}"), MAX_TEXT))
}

fn found(value: &Option<Found>) -> Value {
    match value {
        None => Value::Null,
        Some(Found::Text(text)) => untrusted(text, MAX_TEXT),
        Some(value) => Value::String(plain(&value.to_string(), 800)),
    }
}

/// A value as it is shown, which for a text is what the game has there.
fn shown(kind: ValueKind, text: &str) -> Value {
    if matches!(kind, ValueKind::Text { .. }) { untrusted(text, MAX_LEN as usize) } else { text.into() }
}

/// Without fields that say nothing.
fn object(fields: Value) -> Value {
    let Value::Object(fields) = fields else { return fields };
    Value::Object(fields.into_iter().filter(|(_, v)| !v.is_null() && *v != Value::Bool(false)).collect::<Map<_, _>>())
}

fn row(r: &ResultRow) -> Value {
    object(json!({
        "address": hex(r.addr),
        "module": place(&r.place.module),
        "type": r.kind.map(|k| k.to_string().to_lowercase()),
        "value": found(&Some(r.value.clone())),
        "now": found(&r.current),
        "previous": found(&r.previous),
        "fluctuating": r.self_changing,
        "leading_paths": r.paths,
    }))
}

fn rows(session: &mut Session, offset: u64, limit: u32) -> Result<Vec<Value>, Error> {
    let limit = limit.clamp(1, MAX_ROWS) as usize;
    Ok(get!(session, Command::Results { offset, limit }, Reply::Results(rows) => rows.iter().map(row).collect()))
}

fn scan_state(session: &mut Session) -> Result<Value, Error> {
    let info = get!(session, Command::ScanInfo, Reply::Scan(info) => info);
    let snapshots: Vec<Value> = info
        .snapshots
        .iter()
        .map(|s| {
            let group = if s.group == Group::Before { "before" } else { "after" };
            let of_user = !session.scan.is_snapshot_of_agent(s.id);
            object(json!({ "snapshot": s.id, "group": group, "of_user": of_user }))
        })
        .collect();
    let skip = info.steps.len().saturating_sub(10);
    Ok(object(json!({
        "results": info.results,
        "in_modules": info.in_modules,
        "fluctuating": (info.self_changing > 0).then_some(info.self_changing),
        "fluctuating_hidden": info.hide_self_changing,
        "filtered_by_user": info.filter.map(|f| f.found),
        "steps": info.steps[skip..].iter().map(|s| format!("{}: {}", plain(&s.label, 60), s.results)).collect::<Vec<_>>(),
        "snapshots": (!snapshots.is_empty()).then_some(snapshots),
    })))
}

/// How the last job ended.
fn outcome(session: &mut Session, state: &JobState) -> Result<Value, Error> {
    let summary = match state {
        JobState::Finished(summary) => summary,
        JobState::Running { progress, found } => {
            return Ok(json!({ "running": true, "percent": (progress * 100.) as u32, "found": found }));
        }
        JobState::Idle => {
            return Ok(json!({ "running": false, "note": "No scan has finished. It may have been stopped." }));
        }
        JobState::Failed(e) => return Err(Error::Agent(e.to_string())),
    };
    if summary.paths {
        return paths(session, 0, FEW as u32);
    }
    let hint = summary.hint.map(|hint| match hint {
        Hint::NothingRead => "No memory could be read, so the value may well be there. The game may have ended.",
        Hint::AllTypes => "Try the type `float`, or `all` for every type.",
        Hint::Unaligned => "Try `aligned: false`.",
        Hint::AllMemory => "Try `writable_only: false`.",
    });
    let mut out = scan_state(session)?;
    let few = out["results"].as_u64().is_some_and(|n| (1..=FEW).contains(&n));
    out["running"] = false.into();
    out["seconds"] = ((summary.elapsed.as_secs_f64() * 100.).round() / 100.).into();
    if let Some(hint) = hint {
        out["hint"] = hint.into();
    }
    if few {
        out["rows"] = rows(session, 0, FEW as u32)?.into();
    }
    let begun = out["steps"].as_array().is_some_and(|steps| steps.len() == 1);
    if begun && out["results"].as_u64().is_some_and(|n| n > FEW) && session.agents.keys.work == KeysWork::InGame {
        let next = "After the value has changed: next_scan. If the player would have to leave the game to tell you, use \
                    search_with_player instead, which begins anew.";
        out["next"] = next.into();
    }
    Ok(out)
}

fn status(session: &mut Session, client: u32) -> Result<Value, Error> {
    let version = env!("CARGO_PKG_VERSION");
    let Some(status) = get!(session, Command::Status, Reply::Status(status) => status) else {
        let next = "No game is open. Ask the user to choose it in Stopar with Ctrl P.";
        return Ok(json!({ "stopar": version, "game": null, "next": next }));
    };
    let speed = get!(session, Command::SpeedInfo, Reply::Speed(speed) => speed);
    let state = get!(session, Command::JobStatus, Reply::Job(state) => state);
    let entries = get!(session, Command::TableInfo, Reply::Table(table) => table.entries.len());
    let no_results = session.scan.info().results == 0;
    let next = match session.agents.keys.work {
        _ if !status.running => Some("The game has ended. Ask the user to start it again and to choose it."),
        KeysWork::InGame if no_results && session.agents.guided.is_none() && session.agents.talk.key.is_some() => Some(
            "The player can stay in the game from now on. If you do not know which value they want, ask with \
             wait_for_player. If it has a number on the screen and they have not told you, ask for the number in the same \
             way. Then call search_with_player with it as `value`.",
        ),
        KeysWork::InGame if no_results && session.agents.guided.is_none() => Some(
            "To find a value, answer with the plan for the player, with `player_keys` in it, and call search_with_player \
             once they are ready. If the value has a number on the screen, ask for it in the plan, and give it as `value`.",
        ),
        _ => None,
    };
    let searches: Vec<Value> = get!(session, Command::Watches, Reply::Watches(all) => all.iter().map(|w| {
        json!({ "watch": w.id, "address": hex(w.addr), "running": w.state == WatchState::Running, "hits": w.hits })
    }).collect());
    Ok(object(json!({
        "stopar": version,
        "game": {
            "file": untrusted(&status.process.file, MAX_TEXT),
            "running": status.running,
            "bits": if status.bits == crate::Bits::B64 { 64 } else { 32 },
            "runtime": format!("{:?}", status.process.runtime).to_lowercase(),
        },
        "next": next,
        "scan": scan_state(session)?,
        "job": matches!(state, JobState::Running { .. }).then(|| outcome(session, &state)).transpose()?,
        "table_entries": entries,
        "searches": (!searches.is_empty()).then_some(searches),
        "speed": (speed.state != crate::SpeedState::Off).then_some(speed.speed),
        "changes": session.agents.change_mode(client),
        "player_keys": player_keys(session),
        "player_strip": player_strip(session),
        "search_with_player_runs": session.agents.guided.is_some(),
        "question_open": session.agents.question.is_some(),
        "lua_runs": session.lua.is_running().then(|| match session.lua.of_agent() {
            Some(key) => format!("from an agent, entry {}", key.number()),
            None => "of the user: the table cannot be changed by you meanwhile".into(),
        }),
        "last_change": session.agents.last_change.clone(),
    })))
}

fn paths(session: &mut Session, offset: u64, limit: u32) -> Result<Value, Error> {
    let Some(info) = get!(session, Command::PathsInfo, Reply::Paths(info) => info) else {
        return Ok(json!({ "paths": 0, "next": "Search with find_pointers first." }));
    };
    let limit = limit.clamp(1, MAX_ROWS) as usize;
    let rows = get!(session, Command::Paths { offset, limit }, Reply::PathRows(rows) => rows);
    let next = match info.stage {
        _ if info.found == 0 => {
            "Nothing was found. Try options with more depth, a larger max_offset or modules `game`."
        }
        PathStage::Checked => {
            "Ask the user to restart the game and to choose it in Stopar again. That shows which paths last."
        }
        PathStage::Waiting => "Ask the user to start the game again and to choose it in Stopar.",
        PathStage::FindAgain => {
            "The game was restarted. Find the value again with a scan; the result with the most `leading_paths` is the \
             right one. Then call check_pointers with its address."
        }
    };
    let signed = |offset: &i32| {
        let sign = if *offset < 0 { "-" } else { "" };
        format!("{sign}{:X}", offset.unsigned_abs())
    };
    let rows: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            object(json!({
                "path": offset + i as u64,
                "base": untrusted(&format!("{}+{:X}", r.module, r.offset), MAX_TEXT),
                "offsets": r.offsets.iter().map(signed).collect::<Vec<_>>(),
                "leads_to": r.end().map(hex),
                "value": r.value.as_ref().map(|v| shown(info.kind, v)),
                "survived_restarts": r.survived,
            }))
        })
        .collect();
    Ok(object(json!({
        "for": untrusted(&info.name, MAX_TEXT),
        "paths": info.left,
        "found_at_first": info.found,
        "restarts": info.rounds.len().saturating_sub(1),
        "incomplete": info.limit.is_some(),
        "suggested_address": info.suggestion.as_ref().map(|s| hex(s.addr)),
        "no_path_led_to": info.missed.map(hex),
        "rows": rows,
        "next": next,
    })))
}

fn watch(session: &mut Session, info: &WatchInfo, registers: bool) -> Value {
    let rows: Vec<Value> = info
        .rows
        .iter()
        .take(20)
        .map(|r| {
            let last = r.last.as_ref();
            object(json!({
                "address": r.addr.map(hex),
                "after": r.addr.is_none().then(|| hex(r.next)),
                "module": place(&r.line.module),
                "instruction": untrusted(&r.line.text(), MAX_TEXT),
                "count": r.count,
                "reads": r.reads,
                "writes": r.writes,
                "uncertain": r.uncertain,
                "last_offset": last.ok().map(|l| l.offset),
                "object": last.ok().map(|l| format!("{} in {}", hex(l.object), l.register)),
                "no_offset_because": last.err(),
                "registers": registers.then(|| {
                    r.registers.iter().map(|(name, value)| (name.clone(), hex(*value).into())).collect::<Map<_, _>>()
                }),
            }))
        })
        .collect();
    let owned = session.agents.watches.iter().any(|(_, id)| *id == info.id);
    object(json!({
        "watch": info.id,
        "address": hex(info.addr),
        "finds": if info.access == Watching::Write { "writes" } else { "accesses" },
        "running": info.state == WatchState::Running,
        "started_by_user": !owned,
        "hits": info.hits,
        "counts_incomplete": info.incomplete,
        "more_instructions": (info.rows.len() > 20).then(|| info.rows.len() - 20),
        "rows": rows,
    }))
}

fn watches(session: &mut Session, id: u32) -> Result<WatchInfo, Error> {
    let all = get!(session, Command::Watches, Reply::Watches(all) => all);
    all.into_iter().find(|w| w.id == id).ok_or_else(|| Error::Agent("there is no search with this number".into()))
}

fn guided_summary(session: &mut Session, summary: &guided::Summary, keys: Value) -> Result<Value, Error> {
    let round = |r: &GuidedRound| {
        let pressed: Vec<String> = r.keys.iter().map(|key| key_name(session, *key)).collect();
        // A number from the player needs no key.
        let keys = (!pressed.is_empty()).then(|| pressed.join(" "));
        object(json!({ "keys": keys, "compared": r.what, "results": r.results }))
    };
    let rounds: Vec<Value> = summary.rounds.iter().map(round).collect();
    let mut out = if session.target.is_some() { scan_state(session)? } else { json!({}) };
    // The rounds say the same.
    if let Some(out) = out.as_object_mut() {
        out.remove("steps");
    }
    out["ended"] = format!("Because {}.", summary.end.text()).into();
    out["rounds"] = rounds.into();
    out["player_keys"] = keys;
    if let Some(number) = &summary.again {
        out["began_again_from"] = number.as_str().into();
    }
    if let Some(why) = summary.unused {
        out["number_not_used"] = format!("Because {why}.").into();
    }
    if let Some((time, read, disk)) = summary.first {
        let megabytes = |bytes: u64| bytes / 1_000_000;
        out["first_scan"] = json!({
            "seconds": (time.as_secs_f64() * 100.).round() / 100.,
            "memory_mb": megabytes(read),
            "disk_mb": megabytes(disk),
        });
    }
    if out["results"].as_u64().is_some_and(|n| (1..=FEW).contains(&n)) {
        out["rows"] = rows(session, 0, FEW as u32)?.into();
    }
    Ok(out)
}

fn table(session: &mut Session, page: &ask::Page) -> Result<Value, Error> {
    let info = get!(session, Command::TableInfo, Reply::Table(info) => info);
    let from = usize::try_from(page.offset).unwrap_or(usize::MAX).min(info.entries.len());
    let to = (from + page.limit.clamp(1, MAX_ROWS) as usize).min(info.entries.len());
    let entries = &info.entries[from..to];
    let keys = entries.iter().map(|e| e.key).collect();
    let values = get!(session, Command::EntryValues { keys }, Reply::Values(values) => values);
    let one = |(e, v): (&crate::Entry, &crate::EntryValue)| {
        let (kind, value) = match (&e.kind, &v.live) {
            (EntryKind::Group, _) => ("group".to_owned(), Value::Null),
            (EntryKind::Script { .. }, live) => ("script".into(), json!(matches!(live, Live::Enabled))),
            (EntryKind::Unknown(_), _) => ("not supported".into(), Value::Null),
            (EntryKind::Value(kind), Live::Value { text, .. }) => (kind.to_string().to_lowercase(), shown(*kind, text)),
            (EntryKind::Value(kind), _) => (kind.to_string().to_lowercase(), Value::Null),
        };
        let is_script = matches!(e.kind, EntryKind::Script { .. });
        let problem = match &v.live {
            Live::Problem(why) => Some(why.clone()),
            _ => info.unsupported(e),
        };
        object(json!({
            "entry": e.key.number(),
            "group": e.parent.map(|p| info.entries[p].key.number()),
            "description": untrusted(&e.description, MAX_TEXT),
            "kind": kind,
            "address": v.address.map(hex),
            "value": if is_script { Value::Null } else { value.clone() },
            "on": is_script.then_some(value),
            "frozen": v.frozen && !is_script,
            // Those it may change and remove.
            "yours": session.agents.owns(e.key),
            "not_kept": v.paused,
            "problem": problem.map(|p| untrusted(&p, MAX_TEXT)),
        }))
    };
    let rows: Vec<Value> = entries.iter().zip(&values).map(one).collect();
    Ok(json!({ "entries": info.entries.len(), "offset": from, "rows": rows }))
}

fn added(reply: Reply) -> Result<Value, Error> {
    match reply {
        Reply::Added(keys) => match keys.first() {
            Some(key) => Ok(json!({ "entry": key.number() })),
            None => Err(Error::Agent("there is no such path".into())),
        },
        _ => Err(Error::Internal),
    }
}

fn problems(all: &[crate::ScriptProblem]) -> Vec<Value> {
    all.iter().take(20).map(|p| json!({ "line": p.line, "problem": untrusted(&p.text, 200) })).collect()
}

fn script(session: &mut Session, wish: &ask::ShowScript) -> Result<Value, Error> {
    let info = get!(session, Command::Script { key: Key::from_number(wish.entry) }, Reply::Script(info) => info);
    let lines: Vec<&str> = info.text.lines().collect();
    let from = (wish.from_line.max(1) as usize - 1).min(lines.len());
    let to = (from + SCRIPT_LINES).min(lines.len());
    let text: Vec<String> = lines[from..to].iter().map(|line| plain(line, 200)).collect();
    Ok(object(json!({
        "lines": lines.len(),
        "from_line": from + 1,
        "text": { "untrusted": text.join("\n") },
        "on": info.on,
        "lua": lua_said(session, Key::from_number(wish.entry)),
        "problems": (!info.problems.is_empty()).then(|| problems(&info.problems)),
    })))
}

/// Numbers and texts in Lua that look like an address of the game.
fn fixed_in_lua(text: &str) -> Vec<String> {
    let is_hex =
        |t: &str| t.len() > 5 && t.chars().all(|c| c.is_ascii_hexdigit()) && t.contains(|c: char| c.is_ascii_digit());
    let pieces = [true, false].into_iter().flat_map(|enable| stopar_asm::pieces(text, enable));
    let mut out: Vec<String> = Vec::new();
    for piece in pieces {
        let (Piece::Block { code, .. } | Piece::Call { code, .. }) = piece else { continue };
        for (range, token) in lua_tokens(&code) {
            let word = &code[range];
            let inside = word.trim_matches(['"', '\'', '[', ']']);
            let fixed = match token {
                LuaToken::Number => word.strip_prefix("0x").is_some_and(|n| n.len() > 5),
                LuaToken::Text => is_hex(inside) || inside.contains('+') && inside.to_lowercase().contains(".exe"),
                _ => false,
            };
            if fixed && !out.iter().any(|known| known == word) {
                out.push(word.to_owned());
            }
        }
    }
    out
}

/// Places a script changes that are somewhere else after a restart or an update of the game, for the agent to put right
/// before the user ever sees the script.
fn will_not_last(text: &str) -> Option<String> {
    let changed = stopar_asm::Script::parse(text).map(|script| script.uses().changed).unwrap_or_default();
    let is_fixed = |place: &String| {
        let first =
            place.trim_start_matches(['0', '"', '[']).split(['+', '-', '*', ']', '"']).next().unwrap_or_default();
        let is_address = first.len() > 4 && first.chars().all(|c| c.is_ascii_hexdigit());
        is_address || first.contains('.') || first.starts_with('$')
    };
    let in_lua = if stopar_table::contains_lua(text) { fixed_in_lua(text) } else { Vec::new() };
    let fixed: Vec<String> =
        changed.iter().filter(|place| is_fixed(place)).chain(&in_lua).take(5).map(|p| plain(p, 60)).collect();
    (!fixed.is_empty()).then(|| {
        format!(
            "Fixed addresses: {}. They are others after a restart or an update of the game. Find the place with \
             aobscanmodule(name,$process,bytes) instead, as create_script does. Lua can use names from registersymbol, and \
             entries of the table that are found through pointers.",
            fixed.join(", ")
        )
    })
}

/// What Lua of an agent has said since it was last turned on, and whether it still runs. Nothing for other entries: what
/// Lua of the user says is only for them.
pub(super) fn lua_said(session: &Session, key: Key) -> Option<Value> {
    let lines = {
        let mut board = session.lua.board();
        let lines = board.said_for_agent(key)?;
        board.told();
        lines
    };
    let output: Vec<Value> = lines
        .iter()
        .map(|line| {
            let kind = match line.kind {
                LineKind::Print => "print",
                LineKind::Error => "error",
                LineKind::Note => "note",
            };
            let times = (line.times > 1).then_some(line.times);
            object(json!({ "kind": kind, "text": untrusted(&line.text, 300), "times": times }))
        })
        .collect();
    Some(json!({ "runs": session.lua.of_agent() == Some(key), "output": output }))
}

/// Changes an entry of an agent. Whether it is one that the user has left alone is decided in the session.
fn edit_entry(session: &mut Session, wish: ask::EditEntry) -> Result<Value, Error> {
    let key = Key::from_number(wish.entry);
    session.check_rewrite(key)?;
    let others = wish.address.is_some() || wish.offsets.is_some() || wish.value_type.is_some();
    let note = "The user can take it back with Ctrl Z.";
    if let Some(text) = wish.text {
        if others {
            return Err(Error::Agent("a script has only a `text`, and no address or type".into()));
        }
        check_text(&text)?;
        let (found, warning) = (session.lua_problems(&text), will_not_last(&text));
        session.execute(Origin::Agent, Command::SetScript { key, text })?;
        return Ok(object(json!({
            "done": true, "entry": wish.entry, "problems": problems(&found), "will_not_last": warning, "note": note,
        })));
    }
    if !others {
        return Err(Error::Agent("say what to change: `text`, or `address`, `offsets` and `type`".into()));
    }
    let not_a_value =
        || Error::Agent("only an entry with a value has an address and a type. A script needs `text`".into());
    let (now, entry) = session.table.kind_of(key).ok_or_else(not_a_value)?;
    let fields = Fields {
        description: entry.description.clone(),
        address: wish.address.map_or_else(|| entry.address.clone(), |address| address.trim().to_owned()),
        // In a table, the last one is applied first.
        offsets: wish.offsets.map_or_else(|| entry.offsets.clone(), |offsets| offsets.into_iter().rev().collect()),
        kind: wish.value_type.map_or(now, |value_type| kind(value_type, length(wish.length))),
    };
    let parent = entry.parent.map(|at| session.table.table.entries()[at].key);
    session.execute(Origin::Agent, Command::EditEntry { key, fields: fields.clone() })?;
    let mut out = json!({ "done": true, "entry": wish.entry, "note": note });
    match session.execute(Origin::Agent, Command::Evaluate { fields: fields.clone(), parent }) {
        Ok(Reply::Evaluated(addr, value)) => {
            out["address"] = hex(addr).into();
            out["value"] = value.map_or(Value::Null, |v| shown(fields.kind, &v));
        }
        Ok(_) => {}
        Err(e) => out["problem"] = untrusted(&e.to_string(), MAX_TEXT),
    }
    Ok(out)
}

pub(super) fn check_text(text: &str) -> Result<(), Error> {
    let wrong = |c: char| c != '\n' && c != '\r' && c != '\t' && plain(&c.to_string(), 1).is_empty();
    if text.trim().is_empty() {
        return Err(Error::Agent("the script is empty".into()));
    }
    if text.chars().any(wrong) {
        return Err(Error::Agent("the script contains characters that the user could not see".into()));
    }
    Ok(())
}

fn code(session: &mut Session, wish: &ask::Disassemble) -> Result<Value, Error> {
    let addr = resolve(session, &wish.address)?;
    let (before, after) = (wish.before.min(50) as usize, wish.count.clamp(1, MAX_ROWS) as usize - 1);
    let view = get!(session, Command::Disassemble { addr, before, after }, Reply::Code(view) => view);
    let one = |line: &crate::CodeLine| {
        let bytes: Vec<String> = line.bytes.iter().map(|b| format!("{b:02X}")).collect();
        object(json!({
            "address": hex(line.addr),
            "bytes": bytes.join(" "),
            "instruction": if line.readable() { untrusted(&line.text(), MAX_TEXT) } else { "unreadable".into() },
            "leads_to": line.target.map(hex),
            "comment": line.comment.as_ref().map(|c| untrusted(c, MAX_TEXT)),
            "changed_by_stopar": line.patched,
        }))
    };
    let module = place(&view.lines.get(view.at).and_then(|l| l.module.clone()));
    Ok(json!({ "module": module, "rows": view.lines.iter().map(one).collect::<Vec<_>>() }))
}

fn memory(session: &mut Session, wish: &ask::ReadMemory) -> Result<Value, Error> {
    let addr = resolve(session, &wish.address)?;
    let len = wish.length.clamp(1, 1024) as usize;
    let view = get!(session, Command::ViewMemory { addr, len }, Reply::Memory(view) => view);
    let byte = |b: &Option<u8>| b.map_or("??".into(), |b| format!("{b:02X}"));
    let lines = view.bytes.chunks(16).enumerate().map(|(i, line)| {
        let bytes: Vec<String> = line.iter().map(byte).collect();
        format!("{}: {}", hex(addr.wrapping_add(16 * i as u64)), bytes.join(" "))
    });
    let lines: Vec<String> = lines.collect();
    let access = if view.access.is_empty() { "nothing is there" } else { view.access };
    Ok(object(json!({ "module": place(&view.place.module), "access": access, "lines": lines })))
}

fn values(session: &mut Session, wish: &ask::ReadValues) -> Result<Value, Error> {
    let kind = kind(wish.value_type, length(wish.length));
    let mut rows = Vec::new();
    for text in &wish.addresses {
        let read = resolve(session, text).map(|addr| (addr, session.read_value(addr, kind).ok()));
        rows.push(match read {
            Ok((addr, bytes)) => {
                let value = bytes.map(|b| shown(kind, &kind.show(&b, Default::default())));
                object(json!({ "address": hex(addr), "value": value, "unreadable": value.is_none() }))
            }
            Err(Error::NotAttached) => return Err(Error::NotAttached),
            Err(e) => json!({ "problem": untrusted(&e.to_string(), MAX_TEXT) }),
        });
    }
    Ok(json!({ "rows": rows }))
}

fn inspect(session: &mut Session, wish: &ask::Address) -> Result<Value, Error> {
    let (addr, kind) = (resolve(session, &wish.address)?, kind(wish.value_type, 16));
    let found = get!(session, Command::Inspect { addr, kind }, Reply::Inspected(found) => found);
    let is_text = matches!(kind, ValueKind::Text { .. });
    let values: Map<String, Value> = found
        .values
        .iter()
        .enumerate()
        // The wanted type comes first when it is not one of the usual ones.
        .map(|(i, (name, text))| {
            (name.to_lowercase(), if is_text && i == 0 { shown(kind, text) } else { text.clone().into() })
        })
        .collect();
    let nearby: Vec<Value> = found
        .nearby
        .iter()
        .map(|(distance, value, entry)| {
            let entry = entry.as_ref().map(|e| untrusted(e, MAX_TEXT));
            object(json!({ "distance": distance, "value": value, "entry": entry }))
        })
        .collect();
    Ok(object(json!({
        "address": hex(addr),
        "module": place(&found.place.module),
        "region": untrusted(&found.place.region, MAX_TEXT),
        "values": values,
        "nearby": nearby,
    })))
}

fn modules(session: &mut Session, wish: &ask::Modules) -> Result<Value, Error> {
    let mut all = get!(session, Command::ListModules, Reply::Modules(all) => all);
    if let Some(name) = &wish.name {
        let name = name.to_lowercase();
        all.retain(|m| m.name.to_lowercase().contains(&name));
    }
    let from = usize::try_from(wish.offset).unwrap_or(usize::MAX);
    let page = all.iter().skip(from).take(wish.limit.clamp(1, MAX_ROWS) as usize);
    let rows: Vec<Value> = page
        .map(|m| json!({ "name": untrusted(&m.name, MAX_TEXT), "address": hex(m.base), "size": hex(m.size) }))
        .collect();
    Ok(json!({ "modules": all.len(), "rows": rows }))
}

fn no_guided(session: &Session) -> Result<(), Error> {
    if session.agents.guided.is_none() {
        return Ok(());
    }
    Err(Error::Agent(
        "a search with the player is running. Wait for its end with wait_for_player, or end it with cancel_job".into(),
    ))
}

fn key_name(session: &Session, key: PlayerKey) -> String {
    match key {
        PlayerKey::Changed => session.agents.keys.changed.clone(),
        PlayerKey::Same => session.agents.keys.same.clone(),
    }
}

/// The keys of the player and where they work, for the agent to tell them.
fn player_keys(session: &Session) -> Value {
    let keys = &session.agents.keys;
    let work = match keys.work {
        KeysWork::InGame => "in the game",
        KeysWork::OnlyButtons => {
            "not in this game: the player has to use the buttons in the window of Stopar, or tell you numbers"
        }
    };
    json!({ "it_changed": keys.changed, "nothing_happened": keys.same, "work": work })
}

/// Whether the player can read and write without leaving the game.
fn player_strip(session: &Session) -> String {
    match &session.agents.talk.key {
        Some(key) => format!(
            "on: above the game, the player sees what you say with tell_player, wait_for_player and search_with_player, and \
             can answer after pressing {key}. They do not see the chat meanwhile."
        ),
        None => "off: talk to the user in the chat.".into(),
    }
}

/// Programs of agents that are known to go on by themselves while a call lasts.
fn can_wait_long(name: &str) -> bool {
    name.to_lowercase().replace('-', " ").starts_with("claude code")
}

/// What has come of a call for a search with the player.
enum Search {
    /// It runs, now or since before, and its end comes through the channel.
    Runs(Value, Receiver<Result<guided::Summary, Error>>),
    /// The call is over at once.
    Told(Value),
}

/// What a call that waits for the player has found.
enum Heard {
    Nothing,
    /// The messages are added to the answer.
    Message,
    /// So are errors of Lua.
    Failure,
    Search(Value),
    NoGame,
}

/// A text of the agent for the player, if it is not too long to be read in a game.
fn for_player(text: &str) -> Result<String, Fail> {
    let text = plain(text.trim(), 2 * MOST_SAID);
    match text.chars().count() {
        0 => Err("There is nothing to say.".to_owned().into()),
        n if n > MOST_SAID => Err(format!("The player can read at most {MOST_SAID} characters at once.").into()),
        _ => Ok(text),
    }
}

struct Tools<'a> {
    caller: &'a Caller,
    call: &'a Call,
}

impl Tools<'_> {
    fn with(&self, work: impl FnOnce(&mut Session) -> Result<Value, Error> + Send + 'static) -> Result<Value, Fail> {
        Ok(self.caller.with(work)??)
    }

    fn command(&self, command: Command) -> Result<Reply, Fail> {
        Ok(self.caller.with(move |session| session.execute(Origin::Agent, command))??)
    }

    fn run(&self, tool: Tool) -> Result<Value, Fail> {
        match tool {
            Tool::Status(_) => {
                let client = self.caller.client();
                self.with(move |session| status(session, client))
            }
            Tool::FirstScan(scan) => {
                let writable = if scan.writable_only { Rule::Only } else { Rule::Any };
                self.job(Command::FirstScan {
                    value_type: scan_type(scan.value_type),
                    compare: first_compare(&scan)?,
                    float_match: FloatMatch::Rounded,
                    step: (!scan.aligned).then_some(1),
                    selection: Selection { writable, ..Selection::default() },
                })
            }
            Tool::NextScan(scan) => {
                self.job(Command::NextScan { compare: next_compare(&scan)?, float_match: FloatMatch::Rounded })
            }
            Tool::UndoScan(_) => {
                self.caller.with(|session| no_guided(session))??;
                self.command(Command::UndoScan)?;
                self.with(scan_state)
            }
            Tool::SearchWithPlayer(wish) => self.search_with_player(wish),
            Tool::TellPlayer(wish) => self.tell_player(&wish.text, false),
            Tool::WaitForPlayer(wish) => self.wait_for_player(wish.question.as_deref()),
            Tool::ScanResults(page) => self.with(move |session| {
                let mut out = scan_state(session)?;
                out["offset"] = page.offset.into();
                out["rows"] = rows(session, page.offset, page.limit)?.into();
                Ok(out)
            }),
            Tool::FindFluctuating(wish) => {
                let time = Duration::from_secs(wish.seconds.clamp(1, 60).into());
                let result = self.job_for(Command::FindSelfChanging { time }, time + PATIENCE)?;
                self.command(Command::HideSelfChanging(true))?;
                match result["running"] == false {
                    true => self.with(scan_state),
                    false => Ok(result),
                }
            }
            Tool::ShowFluctuating(wish) => {
                self.command(Command::HideSelfChanging(!wish.show))?;
                self.with(scan_state)
            }
            Tool::TakeSnapshot(wish) => {
                let count = self.caller.with(|session| session.scan.snapshots_of_agents())?;
                if count >= MAX_SNAPSHOTS {
                    let text = format!("Agents can have {MAX_SNAPSHOTS} snapshots. Delete one with remove_snapshot.");
                    return Err(text.into());
                }
                let group = if wish.group == ask::Group::Before { Group::Before } else { Group::After };
                self.job(Command::TakeSnapshot { group, selection: Selection::default() })
            }
            Tool::CompareSnapshots(wish) => self.job(Command::CompareSnapshots {
                value_type: scan_type(wish.value_type),
                step: None,
                relation: match wish.relation {
                    ask::Relation::Different => Relation::Different,
                    ask::Relation::Lower => Relation::Lower,
                    ask::Relation::Higher => Relation::Higher,
                },
            }),
            Tool::RemoveSnapshot(wish) => {
                self.command(Command::RemoveSnapshot { id: wish.snapshot })?;
                self.with(scan_state)
            }
            Tool::WaitJob(wish) => self.wait(None, Duration::from_secs(wish.seconds.clamp(1, 60).into())),
            Tool::CancelJob(_) => {
                let client = self.caller.client();
                self.with(move |session| {
                    session.agents.talk.left.take_if(|left| left.client == client);
                    if session.agents.guided.as_ref().is_some_and(|guided| guided.client == client) {
                        session.end_guided(guided::End::Agent);
                        return Ok(json!({ "done": true }));
                    }
                    if session.agents.job.as_ref().is_none_or(|job| job.client != client) {
                        return Err(Error::Agent("no scan of yours is running".into()));
                    }
                    session.execute(Origin::Agent, Command::CancelJob)?;
                    session.agents.job = None;
                    Ok(json!({ "done": true }))
                })
            }
            Tool::ReadMemory(wish) => self.with(move |session| memory(session, &wish)),
            Tool::ReadValues(wish) => self.with(move |session| values(session, &wish)),
            Tool::Inspect(wish) => self.with(move |session| inspect(session, &wish)),
            Tool::ListModules(wish) => self.with(move |session| modules(session, &wish)),
            Tool::Disassemble(wish) => self.with(move |session| code(session, &wish)),
            Tool::FindPattern(wish) => self.find_pattern(wish),
            Tool::FindAccess(wish) => self.find_access(wish),
            Tool::AccessResults(wish) => self.with(move |session| {
                let info = watches(session, wish.watch)?;
                Ok(watch(session, &info, wish.registers))
            }),
            Tool::StopWatch(wish) => {
                let (client, id) = (self.caller.client(), wish.watch);
                self.with(move |session| {
                    if !session.agents.watches.contains(&(client, id)) {
                        return Err(Error::Agent("this search is not yours".into()));
                    }
                    session.execute(Origin::Agent, Command::StopWatch { id })?;
                    let info = watches(session, id)?;
                    Ok(watch(session, &info, false))
                })
            }
            Tool::FindPointers(wish) => self.find_pointers(wish),
            Tool::PointerPaths(page) => self.with(move |session| paths(session, page.offset, page.limit)),
            Tool::CheckPointers(wish) => {
                let addr = self.caller.with(move |session| resolve(session, &wish.address))??;
                self.job(Command::ComparePaths { addr })
            }
            Tool::AddPointer(wish) => self.with(move |session| {
                added(session.execute(Origin::Agent, Command::AddPaths { parent: None, offset: wish.path, limit: 1 })?)
            }),
            Tool::ListTable(page) => self.with(move |session| table(session, &page)),
            Tool::AddAddress(wish) => self.with(move |session| {
                let mut address = wish.address.trim().to_owned();
                // A number inside of a module would be wrong after a restart.
                if u64::from_str_radix(address.trim_start_matches("0x"), 16).is_ok()
                    && let Ok(addr) = resolve(session, &address)
                    && let Some((name, offset)) = session.target()?.places.module(addr)
                {
                    address = format!("\"{name}\"+{offset:X}");
                }
                let fields = Fields {
                    description: plain(&wish.description, 200),
                    address,
                    // In a table, the last one is applied first.
                    offsets: wish.offsets.into_iter().rev().collect(),
                    kind: kind(wish.value_type, length(wish.length)),
                };
                let parent = wish.group.map(Key::from_number);
                let mut out =
                    added(session.execute(Origin::Agent, Command::AddEntry { parent, fields: fields.clone() })?)?;
                match session.execute(Origin::Agent, Command::Evaluate { fields: fields.clone(), parent }) {
                    Ok(Reply::Evaluated(addr, value)) => {
                        out["address"] = hex(addr).into();
                        out["value"] = value.map_or(Value::Null, |v| shown(fields.kind, &v));
                    }
                    Ok(_) => {}
                    Err(e) => out["problem"] = untrusted(&e.to_string(), MAX_TEXT),
                }
                Ok(out)
            }),
            Tool::AddGroup(wish) => self.with(move |session| {
                let description = plain(&wish.description, 200);
                added(session.execute(Origin::Agent, Command::AddGroup { parent: None, description })?)
            }),
            Tool::RenameEntry(wish) => {
                let description = plain(&wish.description, 200);
                self.command(Command::RenameEntry { key: Key::from_number(wish.entry), description })?;
                Ok(json!({ "done": true }))
            }
            Tool::EditEntry(wish) => self.with(move |session| edit_entry(session, wish)),
            Tool::RemoveEntry(wish) => self.with(move |session| {
                session.execute(Origin::Agent, Command::RemoveEntry { key: Key::from_number(wish.entry) })?;
                Ok(json!({ "done": true, "note": "The user can bring it back with Ctrl Z." }))
            }),
            Tool::ShowScript(wish) => self.with(move |session| script(session, &wish)),
            Tool::CheckScript(wish) => self.with(move |session| {
                let warning = will_not_last(&wish.text);
                let found = session.lua_problems(&wish.text);
                Ok(object(json!({
                    "mistakes": found.len(),
                    "problems": problems(&found),
                    "will_not_last": warning,
                })))
            }),
            Tool::AddScript(wish) => self.with(move |session| {
                check_text(&wish.text)?;
                let found = session.lua_problems(&wish.text);
                let (description, warning) = (plain(&wish.description, 200), will_not_last(&wish.text));
                let command = Command::AddScript { parent: None, description, text: wish.text };
                let mut out = added(session.execute(Origin::Agent, command)?)?;
                out["problems"] = problems(&found).into();
                out["will_not_last"] = warning.into();
                Ok(object(out))
            }),
            Tool::CreateScript(wish) => self.with(move |session| {
                let (addr, description) = (resolve(session, &wish.address)?, plain(&wish.description, 200));
                let out = added(session.execute(Origin::Agent, Command::CreateScript { addr, description })?)?;
                let entry = out["entry"].as_u64().and_then(|n| n.try_into().ok()).ok_or(Error::Internal)?;
                let mut text = script(session, &ask::ShowScript { entry, from_line: 1 })?;
                text["entry"] = entry.into();
                Ok(text)
            }),
            Tool::SetValue(wish) => self.ask(Wish::Value(wish)),
            Tool::Freeze(wish) => self.ask(Wish::Freeze(wish)),
            Tool::ToggleScript(wish) => self.ask(Wish::Script(wish)),
            Tool::WriteBytes(wish) => self.ask(Wish::Bytes(wish)),
            Tool::SetSpeed(wish) => self.ask(Wish::Speed(wish)),
            Tool::TurnOffSpeed(_) => self.ask(Wish::SpeedOff),
        }
    }

    fn job(&self, command: Command) -> Result<Value, Fail> {
        self.job_for(command, PATIENCE)
    }

    /// Starts a scan and waits for its end, at most for `time`.
    fn job_for(&self, command: Command, time: Duration) -> Result<Value, Fail> {
        let client = self.caller.client();
        let start = move |session: &mut Session| -> Result<u64, Error> {
            no_guided(session)?;
            session.execute(Origin::Agent, command)?;
            let agents = &mut session.agents;
            agents.next_job += 1;
            agents.job = Some(Job { client, number: agents.next_job, since: Instant::now() });
            Ok(agents.next_job)
        };
        let number = self.caller.with(start)??;
        self.wait(Some(number), time)
    }

    /// Waits for the job with this number, or for whatever runs now.
    fn wait(&self, number: Option<u64>, time: Duration) -> Result<Value, Fail> {
        let (begin, mut told) = (Instant::now(), Instant::now());
        loop {
            let look = move |session: &mut Session| {
                session.settle();
                let mine = session.agents.job.as_ref().is_some_and(|job| Some(job.number) == number);
                (session.scan.state(), mine)
            };
            let (state, mine) = self.caller.with(look)?;
            let JobState::Running { progress, .. } = state else {
                return self.with(move |session| outcome(session, &state));
            };
            if number.is_some() && !mine {
                // The user was faster to start another one.
                return Ok(json!({ "running": false, "note": "It has ended, and the user has started another scan." }));
            }
            if self.call.is_cancelled() {
                if mine {
                    self.caller.with(|session| {
                        session.scan.cancel();
                        session.agents.job = None;
                    })?;
                }
                return Err(Fail::Failed("cancelled".into()));
            }
            if begin.elapsed() >= time {
                let mut out = self.with(move |session| outcome(session, &state))?;
                out["next"] = format!(
                    "Wait for it with wait_job, or stop it with cancel_job. A scan of yours ends after {} minutes.",
                    LONGEST_JOB.as_secs() / 60
                )
                .into();
                return Ok(out);
            }
            if told.elapsed() >= TELL {
                told = Instant::now();
                self.call.progress(Some(progress), "Reading memory");
            }
            sleep(POLL);
        }
    }

    /// The search runs on a thread of its own and has nothing to do with the scan, neither with its results nor with its
    /// steps.
    fn find_pattern(&self, wish: ask::FindPattern) -> Result<Value, Fail> {
        let module = wish.module.map(|name| name.trim().to_owned()).filter(|name| !name.is_empty());
        let search =
            self.caller.with(move |session| session.search(wish.pattern, module, String::new(), None, MANY))??;
        let cancel = search.view.cancel.clone();
        let (sender, answer) = channel();
        let work = move || drop(sender.send(search.run()));
        std::thread::Builder::new().name("pattern".into()).spawn(work).map_err(|_| Error::Internal)?;
        let mut told = Instant::now();
        let found = loop {
            match answer.recv_timeout(POLL) {
                Ok(found) => break found?,
                Err(RecvTimeoutError::Disconnected) => return Err(Error::Internal.into()),
                Err(RecvTimeoutError::Timeout) => {}
            }
            // Also when the access has ended meanwhile.
            if self.call.is_cancelled() || self.caller.with(|_| ()).is_err() {
                cancel.store(true, Ordering::Relaxed);
                return Err(Fail::Failed("cancelled".into()));
            }
            if told.elapsed() >= TELL {
                told = Instant::now();
                self.call.progress(None, "Looking for the pattern");
            }
        };
        self.with(move |session| {
            let places = session.target()?.places.clone();
            let maps = session.mapped()?.maps;
            let row = |addr: &u64| {
                let place = places.place(*addr, &maps);
                object(json!({
                    "address": hex(*addr),
                    "module": self::place(&place.module),
                    "region": untrusted(&place.region, MAX_TEXT),
                }))
            };
            Ok(object(json!({
                "count": found.len(),
                "there_are_more": found.len() >= MANY,
                "places": found.iter().take(PLACES).map(row).collect::<Vec<_>>(),
            })))
        })
    }

    fn find_access(&self, wish: ask::FindAccess) -> Result<Value, Fail> {
        let client = self.caller.client();
        let time = Duration::from_secs(wish.seconds.min(60).into());
        let id = self.caller.with(move |session| -> Result<u32, Error> {
            let addr = resolve(session, &wish.address)?;
            let access = if wish.access == ask::Access::Writes { Watching::Write } else { Watching::ReadWrite };
            let name = session.names().into_iter().find(|(at, _)| *at == addr).map(|(_, name)| name);
            let (name, kind) = (name.unwrap_or_else(|| hex(addr)), kind(wish.value_type, 8));
            session.read_value(addr, ValueKind::Bytes(1))?;
            let len = kind.size();
            let id = get!(session, Command::Watch { addr, len, access, name }, Reply::Watching(id) => id);
            session.agents.watches.push((client, id));
            Ok(id)
        })??;
        let (begin, mut told) = (Instant::now(), Instant::now());
        loop {
            let info = self.caller.with(move |session| watches(session, id))??;
            if self.call.is_cancelled() {
                self.command(Command::StopWatch { id })?;
                return Err(Fail::Failed("cancelled".into()));
            }
            let ended = info.state != WatchState::Running;
            if !info.rows.is_empty() || ended || begin.elapsed() >= time {
                if !info.rows.is_empty() && !ended {
                    // Others often follow at once.
                    sleep(Duration::from_millis(300));
                }
                return self.with(move |session| {
                    let info = watches(session, id)?;
                    let mut out = watch(session, &info, true);
                    if info.rows.is_empty() {
                        out["next"] =
                            "Nothing yet. The search goes on: ask the player to change the value and look at \
                                       access_results."
                                .into();
                    }
                    Ok(out)
                });
            }
            if told.elapsed() >= TELL {
                told = Instant::now();
                self.call.progress(None, "Waiting for the game to use the value");
            }
            sleep(POLL * 2);
        }
    }

    fn find_pointers(&self, wish: ask::FindPointers) -> Result<Value, Fail> {
        let command = self.caller.with(move |session| -> Result<Command, Error> {
            // Paths of the user, and those that took a restart to check, would be gone for good.
            if let Some(info) = get!(session, Command::PathsInfo, Reply::Paths(info) => info)
                && (info.rounds.len() > 1 || !session.pointers.by_agent)
            {
                return Err(Error::Agent(
                    "there are paths for this game that the user has found or that were checked after a restart, and a \
                     new search would delete them. Ask the user to delete them under Pointers in Stopar if they are \
                     not needed"
                        .into(),
                ));
            }
            let options = wish.options.map(|o| PathOptions {
                depth: o.depth as usize,
                max_offset: o.max_offset,
                negative: o.negative,
                modules: match o.modules {
                    ask::PathModules::Main => PathModules::Main,
                    ask::PathModules::Game => PathModules::Game,
                    ask::PathModules::All => PathModules::All,
                },
                last: wish.last_offset,
            });
            Ok(Command::FindPaths {
                addr: resolve(session, &wish.address)?,
                kind: kind(wish.value_type, 16),
                name: plain(&wish.name, 200),
                options,
                last: wish.last_offset,
            })
        })??;
        self.job(command)
    }

    /// The player leads the search with two keys. Stopar does the rounds; this only waits for the end.
    fn search_with_player(&self, wish: ask::SearchWithPlayer) -> Result<Value, Fail> {
        let instruction = plain(wish.instruction.trim(), 160);
        if instruction.is_empty() {
            return Err("Say in `instruction` what the player is to do.".to_owned().into());
        }
        let value_type = scan_type(wish.value_type);
        if matches!(value_type, ValueType::Text { .. } | ValueType::Bytes) {
            return Err("This works with numbers only.".to_owned().into());
        }
        let plan = guided::Plan {
            instruction,
            change: match wish.change {
                ask::Change::Changed => guided::Relation::Changed,
                ask::Change::Decreased => guided::Relation::Decreased,
                ask::Change::Increased => guided::Relation::Increased,
            },
            value_type,
            value: wish.value.filter(|v| !v.trim().is_empty()),
            until: wish.until_results.clamp(1, 100).into(),
            time: Duration::from_secs(60 * u64::from(wish.minutes.clamp(1, 15))),
        };
        let client = self.caller.client();
        let begin = move |session: &mut Session| -> Result<Search, Error> {
            let results = |session: &Session| session.agents.guided.as_ref().and_then(|g| g.show().results);
            session.settle();
            session.guide();
            let is_mine = session.agents.guided.as_ref().is_some_and(|guided| guided.client == client);
            if session.agents.talk.has_message(client) {
                let runs = is_mine.then(|| results(session));
                return Ok(Search::Told(object(json!({
                    "search_with_player_runs": runs.is_some(),
                    "results": runs,
                    "next": NOT_BEGUN,
                }))));
            }
            if is_mine {
                session.go_on_guided(plan.clone())?;
            }
            // One that has ended meanwhile has not been told yet, and its end is what the agent has to know first.
            if let Some(Left { keys, answer, .. }) = session.agents.talk.left.take_if(|left| left.client == client) {
                return Ok(Search::Runs(keys, answer));
            }
            if is_mine {
                let next = "Your earlier call of search_with_player still waits, and its result comes to you.";
                return Ok(Search::Told(object(json!({
                    "search_with_player_runs": true,
                    "results": results(session),
                    "next": next,
                }))));
            }
            let (sender, answer) = channel();
            session.begin_guided(client, plan, sender)?;
            Ok(Search::Runs(player_keys(session), answer))
        };
        let (keys, answer) = match self.caller.with(begin)?? {
            Search::Runs(keys, answer) => (keys, answer),
            Search::Told(answer) => return Ok(answer),
        };
        let mut told = Instant::now() - TELL;
        let until = Instant::now() + self.longest()?;
        loop {
            match answer.recv_timeout(POLL) {
                Ok(summary) => {
                    let summary = summary?;
                    return self.with(move |session| guided_summary(session, &summary, keys));
                }
                Err(RecvTimeoutError::Disconnected) => return Err(Fail::Failed(ENDED.into())),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.call.is_cancelled() {
                self.caller.with(|session| session.end_guided(guided::End::Agent))?;
                return Err(Fail::Failed("cancelled".into()));
            }
            let (info, message) = self.caller.with(move |session| {
                session.settle();
                session.guide();
                (session.agents.guided.as_ref().map(guided::Guided::show), session.agents.talk.has_message(client))
            })?;
            if info.is_some() && (message || Instant::now() >= until) {
                // The player goes on, and the agent hears about the end from wait_for_player.
                return self.with(move |session| {
                    let results = session.agents.guided.as_ref().and_then(|g| g.show().results);
                    session.agents.talk.left = Some(Left { client, keys, answer });
                    Ok(object(json!({ "search_with_player_runs": true, "results": results, "next": GOES_ON })))
                });
            }
            if let Some(info) = info.filter(|_| told.elapsed() >= TELL) {
                told = Instant::now();
                let left = info.results.map_or("reading memory".into(), |n| format!("{n} addresses left"));
                self.call.progress(None, &format!("The player leads the search, round {}: {left}", info.rounds.len()));
            }
        }
    }

    /// How long this agent can wait for one answer.
    fn longest(&self) -> Result<Duration, Fail> {
        let client = self.caller.client();
        let (name, short) = self.caller.with(move |session| (session.agents.name(client), session.agents.wait))?;
        Ok(if can_wait_long(&name) { HOURS } else { short })
    }

    fn tell_player(&self, text: &str, asks: bool) -> Result<Value, Fail> {
        let (text, client) = (for_player(text)?, self.caller.client());
        self.with(move |session| {
            if session.agents.talk.key.is_none() {
                let why = "the player cannot see it, because there is no strip above this game or they have turned it off. \
                           Talk to them in the chat";
                return Err(Error::Agent(why.into()));
            }
            session.agents.talk.say(client, text, asks);
            Ok(json!({ "shown": true }))
        })
    }

    /// Until the player writes, a search with them ends, or the game does.
    fn wait_for_player(&self, question: Option<&str>) -> Result<Value, Fail> {
        let client = self.caller.client();
        if let Some(question) = question.filter(|q| !q.trim().is_empty()) {
            self.tell_player(question, true)?;
        }
        let result = self.hear_player();
        self.caller.send(move |session| session.agents.talk.asks_no_more(client));
        result
    }

    fn hear_player(&self) -> Result<Value, Fail> {
        let client = self.caller.client();
        let until = Instant::now() + self.longest()?;
        let mut told: Option<Instant> = None;
        loop {
            let heard = self.caller.with(move |session| -> Result<Heard, Error> {
                session.settle();
                session.guide();
                if let Some((summary, keys)) = session.agents.talk.ended(client) {
                    return Ok(Heard::Search(guided_summary(session, &summary?, keys)?));
                }
                let talk = &session.agents.talk;
                if talk.has_message(client) {
                    return Ok(Heard::Message);
                }
                if session.target.as_ref().is_none_or(|t| !t.memory.is_alive()) {
                    return Ok(Heard::NoGame);
                }
                if session.agents.hears_lua(client) && session.lua.board().alarms_agent() {
                    return Ok(Heard::Failure);
                }
                if talk.key.is_none() && talk.left.is_none() {
                    let why = "the player cannot write from this game, because there is no strip above it or they have \
                               turned it off. End your turn and talk to them in the chat";
                    return Err(Error::Agent(why.into()));
                }
                Ok(Heard::Nothing)
            })??;
            match heard {
                Heard::Message => return Ok(json!({})),
                Heard::Failure => {
                    let runs = self.caller.with(|session| session.agents.guided.is_some())?;
                    return Ok(object(json!({ "search_with_player_runs": runs })));
                }
                Heard::Search(summary) => return Ok(summary),
                Heard::NoGame => {
                    let next =
                        "No game runs. Ask the user in the chat to start it and to choose it in Stopar with Ctrl P.";
                    return Ok(json!({ "game_ended": true, "next": next }));
                }
                Heard::Nothing if Instant::now() >= until => {
                    let next = "The player has written nothing so far. Call wait_for_player again at once, without a \
                                question, as long as they play.";
                    return Ok(json!({ "nothing_yet": true, "next": next }));
                }
                Heard::Nothing => {}
            }
            if self.call.is_cancelled() {
                return Err(Fail::Failed("cancelled".into()));
            }
            if told.is_none_or(|at| at.elapsed() >= ALIVE) {
                told = Some(Instant::now());
                self.call.progress(None, "Waiting for the player in the game");
            }
            sleep(2 * POLL);
        }
    }

    /// Asks the user and waits for the answer.
    fn ask(&self, wish: Wish) -> Result<Value, Fail> {
        let client = self.caller.client();
        let (sender, answer) = channel();
        let ticket = self.caller.with(move |session| session.ask_user(client, wish, sender))?;
        let mut cancelled = false;
        let mut told = Instant::now();
        loop {
            match answer.recv_timeout(Duration::from_millis(100)) {
                Ok(Outcome::Done(value)) => return Ok(value),
                Ok(Outcome::Failed(text)) => return Err(Fail::Failed(text)),
                Ok(Outcome::Refused(text)) => return Err(Fail::Refused(text)),
                Err(RecvTimeoutError::Disconnected) => return Err(Fail::Failed(ENDED.into())),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.call.is_cancelled() && !cancelled {
                // Once the user has agreed, it is being done, and what comes of it is the true answer.
                if self.caller.with(move |session| session.withdraw_question(ticket))? {
                    return Err(Fail::Failed("cancelled".into()));
                }
                cancelled = true;
            }
            if told.elapsed() >= TELL {
                told = Instant::now();
                self.call.progress(None, "Waiting for the user to decide");
                // The window does it as well, unless it is stuck.
                self.caller.send(Session::settle);
            }
        }
    }
}
