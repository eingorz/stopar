//! The tools with their parameters. The descriptions are what the agent reads.

use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// Longest text of a script an agent may write.
pub const MAX_SCRIPT: usize = 64 << 10;
/// Longest other text.
pub const MAX_TEXT: usize = 1000;

/// What a tool does, so that an MCP client can treat it accordingly. The window decides on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Does {
    Reads,
    /// Changes the scan or the address table that the user sees, but not the game.
    Shares,
    /// Changes the game, so the user is asked, unless they have allowed it for values in advance.
    Asks,
}

pub struct Definition {
    pub name: &'static str,
    pub description: &'static str,
    pub does: Does,
    pub schema: Map<String, Value>,
}

fn schema<T: JsonSchema>() -> Map<String, Value> {
    let settings = SchemaSettings::draft2020_12().with(|s| {
        s.inline_subschemas = true;
        s.meta_schema = None;
    });
    let mut schema = settings.into_generator().into_root_schema_for::<T>().to_value();
    let object = schema.as_object_mut().map(std::mem::take).unwrap_or_default();
    object.into_iter().filter(|(key, _)| key != "title" && key != "description").collect()
}

macro_rules! tools {
    ($($name:literal $variant:ident($args:ident) $does:ident $description:expr;)+) => {
        /// A call of an agent.
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub enum Tool {
            $(#[serde(rename = $name)] $variant($args),)+
        }

        impl Tool {
            pub fn definitions() -> Vec<Definition> {
                vec![$(Definition {
                    name: $name,
                    description: $description,
                    does: Does::$does,
                    schema: schema::<$args>(),
                },)+]
            }

            pub fn name(&self) -> &'static str {
                match self { $(Self::$variant(_) => $name,)+ }
            }

            pub fn does(&self) -> Does {
                match self { $(Self::$variant(_) => Does::$does,)+ }
            }

            /// From the name and the arguments of a call. The error says what is wrong with them.
            pub fn parse(name: &str, args: Value) -> Result<Self, String> {
                match name {
                    $($name => serde_json::from_value(args).map(Self::$variant).map_err(|e| e.to_string()),)+
                    _ => Err("there is no such tool".into()),
                }
            }
        }
    };
}

tools! {
    "status" Status(Nothing) Reads
        "The game the user has opened, the keys the player has for search_with_player, whether you may change values by \
         yourself, the state of the scan, the running job and the open question. Start here.";
    "first_scan" FirstScan(FirstScan) Shares
        "Starts a new scan of the game's memory and waits up to 20 s for it. To find a value while they play, \
         search_with_player is better, with the number as `value` if there is one. This replaces the current results, which the user sees too. `unknown` is for a value whose number is not shown.";
    "next_scan" NextScan(NextScan) Shares
        "Narrows the results down by the values they have now. The player has to change the value in the game first and \
         tell you, or do something that does not change it. With search_with_player they press a key instead and stay \
         in the game.";
    "undo_scan" UndoScan(Nothing) Shares "Returns to the results before the last scan.";
    "search_with_player" SearchWithPlayer(SearchWithPlayer) Shares
        "The first choice to find a value, such as ammunition, health or money. The player stays in the game and presses \
         one key after the value has changed and another one when nothing has happened; Stopar does a round after each \
         and plays a sound. If the value has a number on the screen, ask for it first and give it as `value`. Without \
         the strip, write them the whole plan with the keys from `status` and end your turn before you call this. It \
         returns when few results are left, when the time is over or when the player ends it, and also when the player \
         writes something. The search goes on then: call it again with the same `change` to go on waiting, with a new \
         `value` if they have told you the number they have now, which is compared at once. It never begins anew while \
         one runs; cancel_job ends that.";
    "tell_player" TellPlayer(TellPlayer) Shares
        "Shows the player one short text above the game, as your words. For what they should know while they play. It does \
         not wait.";
    "wait_for_player" WaitForPlayer(WaitForPlayer) Shares
        "Waits until the player writes to you from the game, until your search with them ends, or until your Lua fails \
         (`lua_failed`, which also comes with the answer of any other tool), and returns that. With \
         `question`, it shows them your question first. Call it whenever you have nothing else to do while they play: \
         otherwise they write and nobody reads it.";
    "scan_results" ScanResults(Page) Reads
        "Found addresses with the value at the last scan and now. `leading_paths` counts the pointer paths that lead \
         there after a restart: the address with the most is the right one.";
    "find_fluctuating" FindFluctuating(Seconds) Shares
        "Watches the results for a time and hides those that change on their own. The player must do nothing meanwhile.";
    "show_fluctuating" ShowFluctuating(Show) Shares "Shows or hides results marked by find_fluctuating.";
    "take_snapshot" TakeSnapshot(TakeSnapshot) Shares
        "Remembers all writable memory in the group before or after an action of the player.";
    "compare_snapshots" CompareSnapshots(CompareSnapshots) Shares
        "Finds values that are the same within both groups of snapshots and differ between them. Replaces the results.";
    "remove_snapshot" RemoveSnapshot(SnapshotId) Shares "Deletes a snapshot that an agent has taken. The numbers are in `status`.";
    "wait_job" WaitJob(Seconds) Reads "Waits for the running scan and tells how far it is or how it ended.";
    "cancel_job" CancelJob(Nothing) Shares "Stops a scan started by you. Earlier results stay.";

    "read_memory" ReadMemory(ReadMemory) Reads "Bytes in hexadecimal, 16 in a line; ?? cannot be read.";
    "read_values" ReadValues(ReadValues) Reads "Values at up to 50 addresses.";
    "inspect" Inspect(Address) Reads "One address: where it lies, its value as several types, and its neighbours.";
    "list_modules" ListModules(Modules) Reads
        "The program and its libraries. An address in a module stays the same after a restart.";
    "disassemble" Disassemble(Disassemble) Reads "Instructions around an address. `comment` says what is known about them.";

    "find_pattern" FindPattern(FindPattern) Reads
        "Counts where a pattern of bytes is and returns the first 20 places, with `module` only in that library. It leaves \
         the results of the scan alone. Use it to see whether a pattern for aobscanmodule fits exactly once, instead of \
         reading the file of the game.";

    "find_access" FindAccess(FindAccess) Shares
        "Finds the instructions that write to a value or access it, with the registers at that moment. Ask the player to \
         change the value while it waits. It ends early once something is found, and the search goes on until \
         stop_watch. `last_offset` is for find_pointers.";
    "access_results" AccessResults(WatchId) Reads "What a search by find_access has found so far.";
    "stop_watch" StopWatch(WatchNumber) Shares "Ends a search by find_access. What it has found stays.";

    "find_pointers" FindPointers(FindPointers) Shares
        "Finds pointer paths to an address, so that it can be found again after a restart. Without options, Stopar \
         begins with the main module and without negative offsets, which is what to try first.";
    "pointer_paths" PointerPaths(Page) Reads "Found paths, the most reliable first, and how to go on with them.";
    "check_pointers" CheckPointers(At) Shares
        "After a restart of the game: keeps only paths that lead to the new address of the value.";
    "add_pointer" AddPointer(AddPointer) Shares "Adds a path from pointer_paths to the address table.";

    "list_table" ListTable(Page) Reads "Entries of the address table with their values. `entry` is the number for others.";
    "add_address" AddAddress(AddAddress) Shares "Adds an address or a pointer to the address table.";
    "add_group" AddGroup(AddGroup) Shares "Adds a group to the address table.";
    "rename_entry" RenameEntry(RenameEntry) Shares "Changes the description of an entry that you have added.";
    "edit_entry" EditEntry(EditEntry) Shares
        "Changes an entry that you have added: the text of a script with `text`, or where a value is with `address`, `offsets` \
         and `type`. Put a script that does not work right here instead of adding a second one. It has to be off, and a \
         value must not be frozen. The user is asked about the new text when it is turned on. What they have changed, \
         frozen or turned on is theirs and cannot be changed.";
    "remove_entry" RemoveEntry(EntryNumber) Shares
        "Removes an entry that you have added, with what is in it, under the same conditions as edit_entry. Clean up what \
         did not work. The user can bring it back with Ctrl Z.";
    "show_script" ShowScript(ShowScript) Reads "Text of a script from the table, up to 200 lines at once. For your script with Lua also what it has printed and its \
         errors.";
    "check_script" CheckScript(ScriptText) Reads
        "Looks for mistakes in an Auto Assembler script, and for Lua functions that Stopar lacks. It is not run. `will_not_last` names fixed \
         addresses, which are others after a restart.";
    "add_script" AddScript(AddScript) Shares "Adds an Auto Assembler script to the table. It stays off. Lua goes between {$lua} and {$asm}.";
    "create_script" CreateScript(CreateScript) Shares
        "Adds a script that replaces the instruction at the address by a jump to its copy, as a start for changes. It \
         stays off, and finds its place again after a restart. The address is that of an instruction, for example from \
         find_access. Change the text, then check_script, edit_entry and toggle_script.";

    "set_value" SetValue(SetValue) Asks "Writes a value once, at an entry of the table or at an address. The user is asked first, unless `status` says that you may do it by yourself.";
    "freeze" Freeze(Freeze) Asks
        "Keeps an entry of the table at a value, or lets it change again. The user is asked first, unless `status` says that you may do it by yourself.";
    "toggle_script" ToggleScript(ToggleScript) Asks
        "Turns a script of the table on or off. The user sees its whole text in the window of Stopar and is asked each time. \
         Only your own script with Lua can be turned off without a question. One with Lua runs alone, and its output comes \
         with the answer and later with show_script.";
    "write_bytes" WriteBytes(WriteBytes) Asks
        "Changes bytes, also code, at most 32 of it. The user is asked each time, and can take it back.";
    "set_speed" SetSpeed(SetSpeed) Asks "Sets the speed of time in the game from 0.1 to 10. The user is asked each time.";
    "turn_off_speed" TurnOffSpeed(Nothing) Asks
        "Lets time in the game return to the real one and puts the original code back. The user is asked each time.";
}

/// An address as text: hexadecimal such as `7F3A10C0`, `game.exe+1A2B`, or `[game.exe+1A2B]+38` through a pointer.
pub type AddressText = String;

/// A number may come as a number or as a text.
fn typed<'de, D: Deserializer<'de>>(from: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Typed {
        Text(String),
        Number(serde_json::Number),
    }
    Ok(match Typed::deserialize(from)? {
        Typed::Text(text) => text,
        Typed::Number(number) => number.to_string(),
    })
}

fn typed_or_none<'de, D: Deserializer<'de>>(from: D) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    struct Typed(#[serde(deserialize_with = "typed")] String);
    Ok(Option::<Typed>::deserialize(from)?.map(|typed| typed.0))
}

fn yes() -> bool {
    true
}

fn fifty() -> u32 {
    50
}

fn ten() -> u32 {
    10
}

fn sixteen() -> u32 {
    16
}

fn four_byte_scan() -> ScanType {
    ScanType::Bytes4
}

fn five() -> u32 {
    5
}

fn four_bytes() -> ValueType {
    ValueType::Bytes4
}

macro_rules! args {
    ($($(#[$attr:meta])* struct $name:ident { $($(#[$field_attr:meta])* $field:ident: $type:ty,)* })+) => {
        $(
            $(#[$attr])*
            #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
            #[serde(deny_unknown_fields)]
            pub struct $name { $($(#[$field_attr])* pub $field: $type,)* }
        )+
    };
}

macro_rules! choice {
    ($($(#[$attr:meta])* enum $name:ident { $($(#[$variant_attr:meta])* $variant:ident = $text:literal,)+ })+) => {
        $(
            $(#[$attr])*
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
            pub enum $name { $($(#[$variant_attr])* #[serde(rename = $text)] $variant,)+ }

            impl $name {
                pub fn text(self) -> &'static str {
                    match self { $(Self::$variant => $text,)+ }
                }
            }
        )+
    };
}

choice! {
    enum ScanType {
        Byte = "byte",
        Bytes2 = "2 bytes",
        Bytes4 = "4 bytes",
        Bytes8 = "8 bytes",
        Float = "float",
        Double = "double",
        All = "all",
        Text = "text",
        TextAnyCase = "text any case",
        TextUtf16 = "text utf-16",
        Bytes = "bytes",
    }
    enum ValueType {
        Byte = "byte",
        Bytes2 = "2 bytes",
        Bytes4 = "4 bytes",
        Bytes8 = "8 bytes",
        Float = "float",
        Double = "double",
        Text = "text",
        TextUtf16 = "text utf-16",
        Bytes = "bytes",
    }
    enum FirstCompare {
        Exact = "exact",
        Bigger = "bigger",
        Smaller = "smaller",
        Between = "between",
        Unknown = "unknown",
    }
    enum NextCompare {
        Exact = "exact",
        Bigger = "bigger",
        Smaller = "smaller",
        Between = "between",
        Increased = "increased",
        Decreased = "decreased",
        IncreasedBy = "increased by",
        DecreasedBy = "decreased by",
        Changed = "changed",
        Unchanged = "unchanged",
    }
    enum Change {
        Changed = "changed",
        Decreased = "decreased",
        Increased = "increased",
    }
    enum Group {
        Before = "before",
        After = "after",
    }
    enum Relation {
        Different = "different",
        Lower = "lower",
        Higher = "higher",
    }
    enum Access {
        Writes = "writes",
        Accesses = "accesses",
    }
    enum PathModules {
        Main = "main",
        Game = "game",
        All = "all",
    }
}

args! {
    struct Nothing {}
    struct FirstScan {
        /// `all` tries every type of number that can hold the value and gives more results.
        #[serde(rename = "type")]
        value_type: ScanType,
        compare: FirstCompare,
        /// A number as the game shows it, a hexadecimal one with `0x`, a text, or bytes such as `48 8B ?? 10`. Not for
        /// `unknown`.
        #[serde(default, deserialize_with = "typed_or_none")]
        value: Option<String>,
        /// The upper end for `between`.
        #[serde(default, deserialize_with = "typed_or_none")]
        value2: Option<String>,
        /// Only memory the game can write to, where values are.
        #[serde(default = "yes")]
        writable_only: bool,
        /// Only addresses that numbers of the type usually have. Turn it off when nothing is found.
        #[serde(default = "yes")]
        aligned: bool,
    }
    struct NextScan {
        compare: NextCompare,
        #[serde(default, deserialize_with = "typed_or_none")]
        value: Option<String>,
        /// The upper end for `between`.
        #[serde(default, deserialize_with = "typed_or_none")]
        value2: Option<String>,
    }
    struct SearchWithPlayer {
        /// What the player is to do, in one short sentence, for example "Fire one shot, then press Home". The window
        /// shows it as your words.
        instruction: String,
        /// What the key for a change means. `decreased` and `increased` narrow down much faster than `changed`.
        change: Change,
        /// The default finds whole numbers and most floats too. `all` takes several times more time and disk space.
        #[serde(rename = "type", default = "four_byte_scan")]
        value_type: ScanType,
        /// The number the game shows now, as the user has told you. The default type finds only whole numbers with it. For
        /// what may have a fraction, such as health, take `all`, which also finds floats that round to it. Without a
        /// number, leave it and the type out.
        #[serde(default, deserialize_with = "typed_or_none")]
        value: Option<String>,
        /// Ends when so few results are left, 1 to 100.
        #[serde(default = "ten")]
        until_results: u32,
        /// Ends after so many minutes, 1 to 15.
        #[serde(default = "five")]
        minutes: u32,
    }
    struct TellPlayer {
        /// One or two short sentences in the language of the player, at most 240 characters.
        text: String,
    }
    struct WaitForPlayer {
        /// A short question to the player, at most 240 characters. Leave it out to only wait.
        #[serde(default)]
        question: Option<String>,
    }
    struct Page {
        #[serde(default)]
        offset: u64,
        /// At most 100.
        #[serde(default = "fifty")]
        limit: u32,
    }
    struct Modules {
        /// Only names that contain this text.
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        offset: u64,
        /// At most 100.
        #[serde(default = "fifty")]
        limit: u32,
    }
    struct Seconds {
        /// At most 60.
        #[serde(default = "ten")]
        seconds: u32,
    }
    struct Show {
        show: bool,
    }
    struct TakeSnapshot {
        group: Group,
    }
    struct CompareSnapshots {
        #[serde(rename = "type")]
        value_type: ScanType,
        /// How the value is after the action.
        relation: Relation,
    }
    struct SnapshotId {
        snapshot: u32,
    }
    struct At {
        /// Hexadecimal such as `7F3A10C0`, `game.exe+1A2B`, or `[game.exe+1A2B]+38` through a pointer.
        address: AddressText,
    }
    struct Address {
        /// Hexadecimal such as `7F3A10C0`, `game.exe+1A2B`, or `[game.exe+1A2B]+38` through a pointer.
        address: AddressText,
        #[serde(rename = "type", default = "four_bytes")]
        value_type: ValueType,
    }
    struct ReadMemory {
        /// Hexadecimal such as `7F3A10C0`, `game.exe+1A2B`, or `[game.exe+1A2B]+38` through a pointer.
        address: AddressText,
        /// At most 1024.
        length: u32,
    }
    struct ReadValues {
        /// Each as for the other tools.
        addresses: Vec<AddressText>,
        #[serde(rename = "type")]
        value_type: ValueType,
        /// Characters of a text or number of bytes, at most 256.
        #[serde(default = "sixteen")]
        length: u32,
    }
    struct Disassemble {
        /// Hexadecimal such as `7F3A10C0` or `game.exe+1A2B`. It should be the start of an instruction.
        address: AddressText,
        /// Instructions before the address, at most 50.
        #[serde(default)]
        before: u32,
        /// Instructions from the address on, at most 100.
        #[serde(default = "sixteen")]
        count: u32,
    }
    struct FindPattern {
        /// Hexadecimal with `??` for any byte, such as `8B 01 ?? D0 89 4?`.
        pattern: String,
        /// The whole name, such as `engine.dll`, or `$process` for the program itself. Without it, all memory is searched.
        #[serde(default)]
        module: Option<String>,
    }
    struct FindAccess {
        /// Hexadecimal such as `7F3A10C0`, `game.exe+1A2B`, or `[game.exe+1A2B]+38` through a pointer.
        address: AddressText,
        #[serde(rename = "type", default = "four_bytes")]
        value_type: ValueType,
        /// `writes` is what you want, unless nothing writes to the value.
        access: Access,
        /// How long to wait for the first instruction, at most 60.
        #[serde(default = "ten")]
        seconds: u32,
    }
    struct WatchId {
        watch: u32,
        /// Also the registers of each instruction.
        #[serde(default)]
        registers: bool,
    }
    struct WatchNumber {
        watch: u32,
    }
    struct FindPointers {
        /// The address of the value now.
        address: AddressText,
        #[serde(rename = "type", default = "four_bytes")]
        value_type: ValueType,
        /// What the value is.
        name: String,
        /// Leave it out at first. Set it when the automatic search found too much or nothing.
        #[serde(default)]
        options: Option<PointerOptions>,
        /// The last offset from find_access. It makes the search much more exact.
        #[serde(default)]
        last_offset: Option<i32>,
    }
    struct PointerOptions {
        /// Most offsets in a path, 1 to 10.
        depth: u32,
        /// Largest offset, for example 4096.
        max_offset: u32,
        /// Also negative offsets, which finds much more.
        #[serde(default)]
        negative: bool,
        /// `main` is the program itself, `game` also its libraries, `all` also those of the system.
        modules: PathModules,
    }
    struct AddPointer {
        /// Position in pointer_paths; 0 is the best one.
        #[serde(default)]
        path: u64,
    }
    struct AddAddress {
        /// Hexadecimal such as `7F3A10C0` or `game.exe+1A2B`.
        address: AddressText,
        /// Hexadecimal offsets of a pointer, the one applied first at the beginning.
        #[serde(default)]
        offsets: Vec<String>,
        #[serde(rename = "type")]
        value_type: ValueType,
        /// Characters of a text or number of bytes, at most 256.
        #[serde(default = "sixteen")]
        length: u32,
        /// What the value is, for the user.
        description: String,
        /// Number of the group to put it into.
        #[serde(default)]
        group: Option<u32>,
    }
    struct AddGroup {
        description: String,
    }
    struct RenameEntry {
        entry: u32,
        description: String,
    }
    struct EditEntry {
        entry: u32,
        /// The whole new text of a script.
        #[serde(default)]
        text: Option<String>,
        /// Hexadecimal such as `7F3A10C0` or `game.exe+1A2B`. What you leave out stays as it is.
        #[serde(default)]
        address: Option<AddressText>,
        /// Hexadecimal offsets of a pointer, the one applied first at the beginning. An empty list means no pointer.
        #[serde(default)]
        offsets: Option<Vec<String>>,
        #[serde(rename = "type", default)]
        value_type: Option<ValueType>,
        /// Characters of a text or number of bytes, at most 256. Only together with `type`.
        #[serde(default = "sixteen")]
        length: u32,
    }
    struct EntryNumber {
        entry: u32,
    }
    struct ShowScript {
        entry: u32,
        /// The first line to show, from 1.
        #[serde(default)]
        from_line: u32,
    }
    struct ScriptText {
        text: String,
    }
    struct AddScript {
        /// With `[ENABLE]` and `[DISABLE]`.
        text: String,
        description: String,
    }
    struct CreateScript {
        /// Hexadecimal such as `7F3A10C0` or `game.exe+1A2B`.
        address: AddressText,
        description: String,
    }
    struct SetValue {
        /// Number of an entry of the table. Otherwise `address` and `type` are needed.
        #[serde(default)]
        entry: Option<u32>,
        #[serde(default)]
        address: Option<AddressText>,
        #[serde(rename = "type", default)]
        value_type: Option<ValueType>,
        #[serde(deserialize_with = "typed")]
        value: String,
    }
    struct Freeze {
        entry: u32,
        /// `false` lets the value change again.
        on: bool,
        /// The value to keep. Without it, the one it has now.
        #[serde(default, deserialize_with = "typed_or_none")]
        value: Option<String>,
    }
    struct ToggleScript {
        entry: u32,
        on: bool,
    }
    struct WriteBytes {
        /// Hexadecimal such as `7F3A10C0` or `game.exe+1A2B`.
        address: AddressText,
        /// Hexadecimal, for example `90 90`.
        bytes: String,
    }
    struct SetSpeed {
        /// 1 is the real pace.
        speed: f64,
    }
}

impl Tool {
    /// Refuses what is longer than it may be. The rest is limited where it is used.
    pub fn check(&self) -> Result<(), String> {
        let short = |text: &str| text.len() <= MAX_TEXT;
        let some = |text: &Option<String>| text.as_deref().is_none_or(short);
        let fits = match self {
            Tool::FirstScan(a) => some(&a.value) && some(&a.value2),
            Tool::NextScan(a) => some(&a.value) && some(&a.value2),
            Tool::SearchWithPlayer(a) => short(&a.instruction) && some(&a.value),
            Tool::TellPlayer(a) => short(&a.text),
            Tool::WaitForPlayer(a) => some(&a.question),
            Tool::Inspect(a) => short(&a.address),
            Tool::CheckPointers(a) => short(&a.address),
            Tool::ListModules(a) => some(&a.name),
            Tool::ReadMemory(a) => short(&a.address),
            Tool::ReadValues(a) => a.addresses.len() <= 50 && a.addresses.iter().all(|a| short(a)),
            Tool::Disassemble(a) => short(&a.address),
            Tool::FindPattern(a) => a.pattern.len() <= 4 * MAX_TEXT && some(&a.module),
            Tool::FindAccess(a) => short(&a.address),
            Tool::FindPointers(a) => short(&a.address) && short(&a.name),
            Tool::AddAddress(a) => {
                short(&a.address)
                    && short(&a.description)
                    && a.offsets.len() <= 32
                    && a.offsets.iter().all(|o| o.len() <= 64)
            }
            Tool::AddGroup(a) => short(&a.description),
            Tool::RenameEntry(a) => short(&a.description),
            Tool::EditEntry(a) => {
                let offsets = a.offsets.as_deref().unwrap_or_default();
                a.text.as_ref().is_none_or(|text| text.len() <= MAX_SCRIPT)
                    && some(&a.address)
                    && offsets.len() <= 32
                    && offsets.iter().all(|o| o.len() <= 64)
            }
            Tool::CheckScript(a) => a.text.len() <= MAX_SCRIPT,
            Tool::AddScript(a) => a.text.len() <= MAX_SCRIPT && short(&a.description),
            Tool::CreateScript(a) => short(&a.address) && short(&a.description),
            Tool::SetValue(a) => some(&a.address) && short(&a.value),
            Tool::Freeze(a) => some(&a.value),
            Tool::WriteBytes(a) => short(&a.address) && short(&a.bytes),
            Tool::Status(_)
            | Tool::UndoScan(_)
            | Tool::ScanResults(_)
            | Tool::FindFluctuating(_)
            | Tool::ShowFluctuating(_)
            | Tool::TakeSnapshot(_)
            | Tool::CompareSnapshots(_)
            | Tool::RemoveSnapshot(_)
            | Tool::WaitJob(_)
            | Tool::CancelJob(_)
            | Tool::AccessResults(_)
            | Tool::StopWatch(_)
            | Tool::PointerPaths(_)
            | Tool::AddPointer(_)
            | Tool::ListTable(_)
            | Tool::RemoveEntry(_)
            | Tool::ShowScript(_)
            | Tool::ToggleScript(_)
            | Tool::SetSpeed(_)
            | Tool::TurnOffSpeed(_) => true,
        };
        if fits { Ok(()) } else { Err("this is longer than Stopar allows".into()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_tool_has_a_plain_schema() {
        let all = Tool::definitions();
        for tool in &all {
            assert_eq!(tool.schema["type"], "object", "{}", tool.name);
            assert_eq!(tool.schema["additionalProperties"], false, "{}", tool.name);
            let text = Value::Object(tool.schema.clone()).to_string();
            assert!(!text.contains("$ref") && !text.contains("$schema"), "{}: {text}", tool.name);
            assert!(tool.name.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
        }
        let mut names: Vec<_> = all.iter().map(|t| t.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all.len());
        // The agent reads all of it at the start of each conversation.
        let size: usize = all.iter().map(|t| t.description.len() + json!(t.schema).to_string().len()).sum();
        assert!(size < 25_000, "{size}");
    }

    #[test]
    fn arguments_are_read_as_agents_write_them() {
        let scan = Tool::parse("first_scan", json!({"type": "4 bytes", "compare": "exact", "value": 100})).unwrap();
        let Tool::FirstScan(scan) = scan else { panic!() };
        assert_eq!((scan.value.as_deref(), scan.writable_only, scan.aligned), (Some("100"), true, true));
        assert!(Tool::parse("set_value", json!({"entry": 1, "value": 1.5})).is_ok());
        assert!(Tool::parse("status", json!({})).is_ok());
        for (name, args) in [
            ("status", json!({"x": 1})),
            ("first_scan", json!({"type": "4 bytes"})),
            ("first_scan", json!({"type": "int", "compare": "exact"})),
            ("set_value", json!({"entry": 1, "value": [1]})),
            ("read_memory", json!({"address": "10", "length": -1})),
            // What an agent can never do has no tool.
            ("attach", json!({"pid": 1})),
            ("allow_agents", json!({"on": true})),
            ("answer", json!({"id": 1, "allow": true})),
            ("run_lua", json!({})),
        ] {
            assert!(Tool::parse(name, args.clone()).is_err(), "{name} {args}");
        }
        let long = Tool::parse("rename_entry", json!({"entry": 1, "description": "x".repeat(MAX_TEXT + 1)})).unwrap();
        assert!(long.check().is_err());
    }
}
