//! The process with Lua. It turns the sandbox on, says so, and only then gets something from a table.

mod runtime;
mod sandbox;

use std::process::exit;
use stopar_lua::protocol::{EXIT_SANDBOX, FromLua, send};

fn main() {
    let parent = std::env::args().nth(1).and_then(|pid| pid.parse().ok());
    let Some(parent) = parent else {
        eprintln!("stopar-lua runs scripts for Stopar and is started by it");
        exit(EXIT_SANDBOX);
    };
    let mut connection = runtime::connection();
    let watch = |()| runtime::watch_time();
    let closed = sandbox::prepare(parent).and_then(watch).and_then(|()| sandbox::close());
    if let Err(why) = closed {
        let _ = send(&mut *connection, &FromLua::Refused { why });
        exit(EXIT_SANDBOX);
    }
    exit(runtime::run(connection));
}
