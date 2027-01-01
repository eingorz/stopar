//! The two keys of the player, taken from the X server while a search by an agent runs.
//!
//! They are taken only while a window of the game has the focus; everybody else gets them as always. Only when no window
//! belongs to the process of the game, for example because another process draws it, are they taken all the time. A
//! player often holds Shift, Ctrl or Alt to run or to crouch, so a key without a modifier counts with them as well,
//! unless another program uses that combination.
//!
//! The game gets nothing of them. Tried in Wine and Proton, 64-bit and 32-bit, with keys held for a while: there is no
//! message, the state of the key stays up, there is no raw input and the game keeps the focus. That holds for keys
//! taken from the root window. Taken from the window of the game itself, Wine learns from the X server that they are
//! down. When the player presses or lets go of another key meanwhile, the game gets that at once, or it would go on
//! running. From then on until it is released, the game can see that the key of the player is down. A native game that
//! reads the keyboard past the X server would see it always.
//!
//! With the key that opens the line for writing, the whole keyboard is taken, in the same step as the key itself, so no
//! letter gets to the game. Keys that are held at that moment are released for the game at once, otherwise the player
//! would go on running. The keyboard is free again when the line is closed and its last key is up, when the game loses
//! the focus or ends, after a minute without a key, and when Stopar crashes, which the X server takes care of.

use crate::keys::{Combination, LOCKS, codes_of, keysym};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        mpsc::{RecvTimeoutError, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};
use stopar_app::LuaKeys;
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        randr::ConnectionExt as _,
        xproto::{
            Allow, AtomEnum, ChangeWindowAttributesAux, ConnectionExt, EventMask, GrabMode, GrabStatus, InputFocus,
            KEY_PRESS_EVENT, KEY_RELEASE_EVENT, KeyPressEvent, MapState, ModMask, Window, WindowClass,
        },
    },
    rust_connection::RustConnection,
};

/// How often new windows of the game are looked for. Some make another one when they go to the whole screen.
const LOOK: Duration = Duration::from_secs(1);
/// Most windows that are looked at in one depth.
const MOST: usize = 4000;
/// How often it is looked up whether a key is still down, when the game has the keyboard again.
const DOWN: Duration = Duration::from_millis(10);
/// What may be held together with a key. The last one is the right Alt of keyboards on which it writes letters.
const HELD: [u16; 4] = [1, 1 << 2, 1 << 3, 1 << 7];

/// Without a key for so long, the line for writing closes by itself. Nobody must be left without a keyboard.
const IDLE: Duration = Duration::from_secs(60);
/// The longest time for letting go of the key that has closed it.
const LET_GO: Duration = Duration::from_secs(3);

/// What whoever has taken keys learns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// The number of a key.
    Pressed(u32),
    /// A key pressed while the whole keyboard is taken: its code and the state, as the X server gives them. Keys that
    /// were held before are left out until they are released. `repeats` means that it is still held from before, so the
    /// player has not pressed it again.
    Written { code: u8, state: u16, repeats: bool },
    /// The keyboard was given back without being asked for, for example because the game has lost the focus.
    Closed,
}

/// Where the game is on the screen, as far as it can be seen there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Place {
    fn contains(self, x: i32, y: i32) -> bool {
        (self.x..self.x + self.width as i32).contains(&x) && (self.y..self.y + self.height as i32).contains(&y)
    }

    /// The part of it that lies in the other one.
    fn within(self, other: Self) -> Option<Self> {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let right = (self.x + self.width as i32).min(other.x + other.width as i32);
        let bottom = (self.y + self.height as i32).min(other.y + other.height as i32);
        let size = |from: i32, to: i32| u32::try_from(to - from).ok().filter(|size| *size > 0);
        Some(Self { x, y, width: size(x, right)?, height: size(y, bottom)? })
    }
}

/// The whole keyboard is taken.
struct Writing {
    last: Instant,
    /// The key that has begun it.
    by: u8,
    /// Keys held since before that.
    stale: Vec<u8>,
    down: Vec<u8>,
    /// The last one that was released, and when. A key that repeats is pressed again in the same moment.
    released: (u8, u32),
    /// The line is closed, and the keyboard only waits for its last key to be released.
    closing: Option<Instant>,
    /// Pressed since then, so they are for the game.
    after: Vec<u8>,
}

/// The code of a key with the modifiers that are held.
type Pressed = (u8, u16);

#[derive(Default)]
struct State {
    windows: Vec<Window>,
    /// The keys are taken with any focus, because the window of the game is not known.
    everywhere: bool,
    /// They are taken now.
    taken: bool,
    /// Which number each of them has.
    ids: HashMap<Pressed, u32>,
    writing: Option<Writing>,
    ended: bool,
}

struct Shared {
    connection: RustConnection,
    root: Window,
    pid: u32,
    /// Each of the keys takes the whole keyboard. Only in a window that is known to belong to the game.
    writes: bool,
    told: Box<dyn Fn(Told) + Send + Sync>,
    state: Mutex<State>,
}

/// The keys return when it is dropped, and also when Stopar crashes.
pub struct GameKeys {
    shared: Arc<Shared>,
    /// Only its end matters, which ends the thread that looks for windows.
    _end: Sender<()>,
}

impl GameKeys {
    /// `None` without an X server.
    pub fn start(display: Option<&str>, pid: u32, pressed: impl Fn(u32) + Send + Sync + 'static) -> Option<Self> {
        let told = move |told| {
            if let Told::Pressed(id) = told {
                pressed(id);
            }
        };
        Self::begin(display, pid, false, Box::new(told))
    }

    /// Each key begins to write, until [`stop_writing`](Self::stop_writing).
    pub fn start_writing(display: Option<&str>, pid: u32, told: impl Fn(Told) + Send + Sync + 'static) -> Option<Self> {
        Self::begin(display, pid, true, Box::new(told))
    }

    fn begin(display: Option<&str>, pid: u32, writes: bool, told: Box<dyn Fn(Told) + Send + Sync>) -> Option<Self> {
        let (connection, screen) = x11rb::connect(display).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        let shared = Arc::new(Shared { connection, root, pid, writes, told, state: Mutex::default() });
        {
            let mut state = shared.state.lock().unwrap();
            let windows = windows_of(&shared.connection, root, pid).unwrap_or_default();
            state.everywhere = windows.is_empty() && !writes;
            shared.follow(&mut state, windows);
        }
        let listens = shared.clone();
        thread::Builder::new().name("keys".into()).spawn(move || listens.listen()).ok()?;
        let (end, ended) = channel();
        let follows = shared.clone();
        let follow = move || {
            while ended.recv_timeout(LOOK) == Err(RecvTimeoutError::Timeout) {
                follows.look();
            }
        };
        thread::Builder::new().name("windows".into()).spawn(follow).ok()?;
        Some(Self { shared, _end: end })
    }

    /// Takes these keys instead of the earlier ones, but not the combinations of `others`. Returns `false` when
    /// another program has one of them or the keyboard does not. Then none is taken.
    pub fn set(&self, keys: &[LuaKeys], others: &[LuaKeys]) -> bool {
        let shared = &self.shared;
        let mut state = shared.state.lock().unwrap();
        shared.release(&mut state);
        state.ids.clear();
        let code = |c: Combination| codes_of(&shared.connection, &[keysym(c.key)?])?.first().copied();
        let find = |keys: &LuaKeys| {
            let combination = Combination::of(&keys.keys).filter(|c| !c.is_writing())?;
            Some((code(combination)?, u16::from(combination.mask())))
        };
        let Some(own) = keys.iter().map(find).collect::<Option<Vec<Pressed>>>() else { return false };
        // A program that has a key everywhere gets it before the game does.
        let plain: Vec<Pressed> = own.iter().flat_map(|(code, mask)| LOCKS.map(|lock| (*code, mask | lock))).collect();
        let free = shared.grab(&plain).len() == plain.len();
        shared.release(&mut state);
        if !free {
            return false;
        }
        let others: Vec<Pressed> = others.iter().filter_map(find).collect();
        for ((code, mask), id) in own.iter().zip(keys.iter().map(|k| k.id)) {
            for held in with_held(*mask) {
                let pressed = (*code, held);
                // With two that fit, such as F5 and Shift F5, the exact one counts.
                let closer = own.iter().any(|(c, m)| c == code && m & held == *m && m & mask == *mask && m != mask);
                if !closer && !others.contains(&pressed) {
                    state.ids.insert(pressed, id);
                }
            }
        }
        shared.update(&mut state);
        true
    }

    /// The line is closed. The keyboard is free as soon as its last key is up.
    pub fn stop_writing(&self) {
        let mut state = self.shared.state.lock().unwrap();
        if let Some(writing) = &mut state.writing {
            writing.closing.get_or_insert_with(Instant::now);
            self.shared.let_go(&mut state);
        }
    }

    /// Whether the X server has a window of the game.
    pub fn knows_game(&self) -> bool {
        !self.shared.state.lock().unwrap().windows.is_empty()
    }

    /// Where the window of the game is, as long as it has the focus.
    pub fn place(&self) -> Option<Place> {
        let shared = &self.shared;
        let window = shared.focused(&shared.state.lock().unwrap())?.0;
        shared.place(window)
    }

    /// Whether the keys are taken from other programs as well, because the window of the game is not known.
    pub fn is_everywhere(&self) -> bool {
        self.shared.state.lock().unwrap().everywhere
    }
}

/// The modifiers together with others that the player may hold.
fn with_held(mask: u16) -> Vec<u16> {
    let mut all: Vec<u16> = (0u16..16)
        .map(|n| HELD.iter().enumerate().filter(|(i, _)| n & 1 << i != 0).fold(mask, |mask, (_, bit)| mask | bit))
        .collect();
    all.sort_unstable();
    all.dedup();
    all
}

impl Shared {
    /// Asks for all of them at once. Returns those that no other program has.
    fn grab(&self, keys: &[Pressed]) -> Vec<Pressed> {
        // The keyboard waits after each key until it is decided here who gets it.
        let (pointer, keyboard) = (GrabMode::ASYNC, GrabMode::SYNC);
        let ask = |(code, mask): &Pressed| {
            self.connection.grab_key(false, self.root, (*mask).into(), *code, pointer, keyboard)
        };
        let asked: Vec<_> = keys.iter().map(|key| (*key, ask(key))).collect();
        let got = asked.into_iter().filter_map(|(key, asked)| asked.ok()?.check().ok().map(|()| key));
        got.collect()
    }

    /// The keys are free when it returns, so that somebody else can take them right after.
    fn release(&self, state: &mut State) {
        state.taken = false;
        let _ = self.connection.ungrab_key(0u8, self.root, ModMask::ANY);
        let _ = self.connection.get_input_focus().map(|reply| reply.reply());
    }

    /// Takes the keys when the game has got the focus, and lets go of them when it has lost it.
    fn update(&self, state: &mut State) {
        if state.writing.is_some() && !self.is_in_game(state) {
            self.end_writing(state);
        }
        let wanted = !state.ended && !state.ids.is_empty() && self.is_in_game(state);
        if wanted && !state.taken {
            let all = state.ids.keys().flat_map(|(code, mask)| LOCKS.map(|lock| (*code, mask | lock)));
            // Combinations that another program has stay with it.
            self.grab(&all.collect::<Vec<Pressed>>());
            state.taken = true;
        } else if !wanted && state.taken {
            self.release(state);
        }
    }

    /// Whether what is typed goes to the game.
    fn is_in_game(&self, state: &State) -> bool {
        state.everywhere || self.focused(state).is_some()
    }

    /// The window of the game that has the focus, and the one in it that gets the keys.
    fn focused(&self, state: &State) -> Option<(Window, Window)> {
        let parent = |window: Window| Some(self.connection.query_tree(window).ok()?.reply().ok()?.parent);
        let under = |window: Window| Some(self.connection.query_pointer(window).ok()?.reply().ok()?.child);
        let focus = self.connection.get_input_focus().ok()?.reply().ok()?;
        // Without a window manager, the focus can be wherever the pointer is.
        let follows_pointer = focus.focus == u32::from(InputFocus::POINTER_ROOT) || focus.focus == self.root;
        let (mut window, next): (Window, &dyn Fn(Window) -> Option<Window>) =
            if follows_pointer { (self.root, &under) } else { (focus.focus, &parent) };
        for _ in 0..8 {
            if state.windows.contains(&window) {
                return Some((window, if follows_pointer { window } else { focus.focus }));
            }
            window = next(window).filter(|next| *next != 0)?;
        }
        None
    }

    /// A game on the whole screen may think that the screen has another size than it has, so the monitor counts then.
    fn place(&self, window: Window) -> Option<Place> {
        let c = &self.connection;
        let size = c.get_geometry(window).ok()?.reply().ok()?;
        let at = c.translate_coordinates(window, self.root, 0, 0).ok()?.reply().ok()?;
        let (x, y) = (i32::from(at.dst_x), i32::from(at.dst_y));
        let own = Place { x, y, width: size.width.into(), height: size.height.into() };
        let atom = |name: &[u8]| Some(c.intern_atom(true, name).ok()?.reply().ok()?.atom);
        let is_whole = || {
            let (state, whole) = (atom(b"_NET_WM_STATE")?, atom(b"_NET_WM_STATE_FULLSCREEN")?);
            let states = c.get_property(false, window, state, AtomEnum::ATOM, 0, 32).ok()?.reply().ok()?;
            Some(states.value32()?.any(|state| state == whole))
        };
        let monitors = c.randr_get_monitors(self.root, true).ok().and_then(|reply| reply.reply().ok());
        // A monitor may be larger than what is drawn on it.
        let all = c.get_geometry(self.root).ok()?.reply().ok()?;
        let all = Place { x: 0, y: 0, width: all.width.into(), height: all.height.into() };
        let monitors: Vec<Place> = monitors
            .into_iter()
            .flat_map(|reply| reply.monitors)
            .map(|m| Place { x: m.x.into(), y: m.y.into(), width: m.width.into(), height: m.height.into() })
            .filter_map(|monitor| monitor.within(all))
            .collect();
        if monitors.is_empty() {
            return own.within(all);
        }
        if is_whole() == Some(true)
            && let Some(monitor) = monitors.iter().find(|m| m.contains(x, y))
        {
            return Some(*monitor);
        }
        // What lies outside of the screen cannot be read. Of a window on two monitors, the larger part counts.
        monitors
            .iter()
            .filter_map(|monitor| own.within(*monitor))
            .max_by_key(|p| u64::from(p.width) * u64::from(p.height))
    }

    /// Codes of all keys that are down.
    fn down(&self) -> Vec<u8> {
        let keys = self.connection.query_keymap().ok().and_then(|reply| reply.reply().ok());
        let keys = keys.map(|reply| reply.keys).unwrap_or_default();
        (8..=255u8).filter(|code| keys[usize::from(code / 8)] & 1 << (code % 8) != 0).collect()
    }

    /// Lets the game know about a key that it has not seen going up or down.
    fn tell_game(&self, window: Window, code: u8, pressed: bool) {
        let kind = if pressed { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT };
        let mask = if pressed { EventMask::KEY_PRESS } else { EventMask::KEY_RELEASE };
        let event = KeyPressEvent {
            response_type: kind,
            detail: code,
            sequence: 0,
            time: x11rb::CURRENT_TIME,
            root: self.root,
            event: window,
            child: 0,
            root_x: 0,
            root_y: 0,
            event_x: 0,
            event_y: 0,
            state: Default::default(),
            same_screen: true,
        };
        let _ = self.connection.send_event(false, window, mask, event);
    }

    /// Takes the whole keyboard. The key that has asked for it is still down and held by us, so there is no gap.
    fn begin_writing(&self, state: &mut State, key: &KeyPressEvent) -> bool {
        let Some((_, window)) = self.focused(state) else { return false };
        let held = self.down();
        let mode = GrabMode::ASYNC;
        let grab = self.connection.grab_keyboard(false, self.root, key.time, mode, mode);
        if !grab.is_ok_and(|reply| reply.reply().is_ok_and(|reply| reply.status == GrabStatus::SUCCESS)) {
            return false;
        }
        held.iter().filter(|code| **code != key.detail).for_each(|code| self.tell_game(window, *code, false));
        let _ = self.connection.flush();
        let stale = held.into_iter().chain([key.detail]).collect();
        let (down, after, released) = (Vec::new(), Vec::new(), (0, 0));
        let (last, by) = (Instant::now(), key.detail);
        state.writing = Some(Writing { last, by, stale, down, released, closing: None, after });
        true
    }

    fn written(&self, writing: &mut Writing, key: &KeyPressEvent) {
        let code = key.detail;
        if writing.stale.contains(&code) {
            return;
        }
        if writing.closing.is_some() {
            if !writing.down.contains(&code) && !writing.after.contains(&code) {
                writing.after.push(code);
            }
            return;
        }
        writing.last = Instant::now();
        let is_down = writing.down.contains(&code);
        if !is_down {
            writing.down.push(code);
        }
        let repeats = is_down || writing.released == (code, key.time);
        (self.told)(Told::Written { code, state: key.state.into(), repeats });
    }

    /// Looks up which keys are still down, and frees the keyboard once the line is closed and they are not.
    fn let_go(&self, state: &mut State) {
        let Some(writing) = &mut state.writing else { return };
        // A key that repeats is released and pressed again, but it stays down.
        let down = self.down();
        for codes in [&mut writing.stale, &mut writing.down, &mut writing.after] {
            codes.retain(|code| down.contains(code));
        }
        if writing.closing.is_some() && writing.down.is_empty() {
            self.end_writing(state);
        }
    }

    fn end_writing(&self, state: &mut State) {
        let Some(writing) = state.writing.take() else { return };
        let _ = self.connection.ungrab_keyboard(x11rb::CURRENT_TIME);
        // What the player holds again or still, such as the key for running.
        let held: Vec<u8> = writing.stale.into_iter().filter(|c| *c != writing.by).chain(writing.after).collect();
        if !held.is_empty()
            && let Some((_, window)) = self.focused(state)
        {
            let down = self.down();
            held.iter().filter(|code| down.contains(code)).for_each(|code| self.tell_game(window, *code, true));
        }
        let _ = self.connection.flush();
        if writing.closing.is_none() {
            (self.told)(Told::Closed);
        }
    }

    /// Learns from now on when these windows get the focus and lose it.
    fn follow(&self, state: &mut State, windows: Vec<Window>) {
        let events = ChangeWindowAttributesAux::new().event_mask(EventMask::FOCUS_CHANGE);
        for window in windows.iter().filter(|window| !state.windows.contains(window)) {
            let _ = self.connection.change_window_attributes(*window, &events);
        }
        state.windows = windows;
    }

    /// Looks for new windows.
    fn look(&self) {
        let Some(now) = windows_of(&self.connection, self.root, self.pid) else { return };
        let mut state = self.state.lock().unwrap();
        // A game that has shown a window is known, even if it has none for a moment.
        if !now.is_empty() || self.writes {
            self.follow(&mut state, now);
            state.everywhere = false;
        }
        let too_long = |w: &Writing| w.closing.map_or(w.last.elapsed() >= IDLE, |at| at.elapsed() >= LET_GO);
        if state.writing.as_ref().is_some_and(too_long) {
            self.end_writing(&mut state);
        }
        self.update(&mut state);
    }

    fn listen(&self) {
        // Keys of the player that are down. After another key, their release goes to the game.
        let (mut down, mut given_back): (Vec<u8>, bool) = (Vec::new(), false);
        let mut released: HashMap<u8, u32> = HashMap::new();
        loop {
            let event =
                if given_back { self.connection.poll_for_event() } else { self.connection.wait_for_event().map(Some) };
            let Ok(event) = event else { return };
            let decide = |mode, time| {
                let _ = self.connection.allow_events(mode, time);
                let _ = self.connection.flush();
            };
            match event {
                Some(Event::KeyPress(key)) if self.state.lock().unwrap().writing.is_some() => {
                    let mut state = self.state.lock().unwrap();
                    if let Some(writing) = &mut state.writing {
                        self.written(writing, &key);
                    }
                }
                Some(Event::KeyRelease(key)) if self.state.lock().unwrap().writing.is_some() => {
                    let mut state = self.state.lock().unwrap();
                    if let Some(writing) = &mut state.writing {
                        writing.released = (key.detail, key.time);
                    }
                    self.let_go(&mut state);
                }
                Some(Event::KeyPress(key)) => {
                    let held = u16::from(key.state) & 0xff & !LOCKS[3];
                    let id = {
                        let state = self.state.lock().unwrap();
                        // The focus may have changed just before the key.
                        let id = state.ids.get(&(key.detail, held)).copied();
                        id.filter(|_| self.is_in_game(&state))
                    };
                    let Some(id) = id else {
                        decide(Allow::REPLAY_KEYBOARD, key.time);
                        given_back = !down.is_empty();
                        continue;
                    };
                    if self.writes {
                        let mut state = self.state.lock().unwrap();
                        if self.begin_writing(&mut state, &key) {
                            (self.told)(Told::Pressed(id));
                        } else {
                            decide(Allow::ASYNC_KEYBOARD, key.time);
                        }
                        continue;
                    }
                    decide(Allow::SYNC_KEYBOARD, key.time);
                    // A held key repeats, either alone or as released and pressed at the same time.
                    let repeats = down.contains(&key.detail) || released.get(&key.detail) == Some(&key.time);
                    if !down.contains(&key.detail) {
                        down.push(key.detail);
                    }
                    if !repeats {
                        (self.told)(Told::Pressed(id));
                    }
                }
                Some(Event::KeyRelease(key)) => {
                    let own = down.contains(&key.detail);
                    decide(if own { Allow::SYNC_KEYBOARD } else { Allow::REPLAY_KEYBOARD }, key.time);
                    if own {
                        down.retain(|code| *code != key.detail);
                        released.insert(key.detail, key.time);
                    }
                    given_back = !own && !down.is_empty();
                }
                Some(Event::FocusIn(_) | Event::FocusOut(_)) => self.update(&mut self.state.lock().unwrap()),
                // The one that ends this thread, see `drop`.
                Some(Event::ClientMessage(_)) => return,
                Some(_) => {}
                None => {
                    thread::sleep(DOWN);
                    let keys = self.connection.query_keymap().ok().and_then(|reply| reply.reply().ok());
                    let Some(keys) = keys.map(|reply| reply.keys) else { return };
                    down.retain(|code| keys[usize::from(code / 8)] & 1 << (code % 8) != 0);
                    given_back = !down.is_empty();
                }
            }
        }
    }
}

/// Windows of the process with what they show, the outermost ones. None when it has only such that were never shown, which
/// programs use for themselves.
fn windows_of(connection: &RustConnection, root: Window, pid: u32) -> Option<Vec<Window>> {
    let atom = |name: &[u8]| Some(connection.intern_atom(true, name).ok()?.reply().ok()?.atom);
    let (pid_atom, state_atom) = (atom(b"_NET_WM_PID")?, atom(b"WM_STATE")?);
    let (mut found, mut shown) = (Vec::new(), false);
    // Window managers put windows into frames of their own.
    let mut level = vec![root];
    for _ in 0..4 {
        // All of them are asked at once, because there can be hundreds.
        let inside: Vec<_> = level.iter().map(|window| connection.query_tree(*window)).collect();
        let inside = inside.into_iter().filter_map(|tree| Some(tree.ok()?.reply().ok()?.children));
        let inside: Vec<Window> = inside.flatten().take(MOST).collect();
        let owners: Vec<_> = inside
            .iter()
            .map(|window| connection.get_property(false, *window, pid_atom, AtomEnum::CARDINAL, 0, 1))
            .collect();
        level.clear();
        for (window, owner) in inside.into_iter().zip(owners) {
            let owner = owner.ok().and_then(|reply| reply.reply().ok()?.value32()?.next());
            if owner != Some(pid) {
                level.push(window);
                continue;
            }
            let about = connection.get_window_attributes(window).ok().and_then(|reply| reply.reply().ok());
            let Some(about) = about.filter(|a| a.class == WindowClass::INPUT_OUTPUT) else { continue };
            // A window manager marks also those that are hidden now.
            let marked = || {
                let state =
                    connection.get_property(false, window, state_atom, AtomEnum::ANY, 0, 1).ok()?.reply().ok()?;
                Some(state.type_ != u32::from(AtomEnum::NONE))
            };
            shown |= about.map_state != MapState::UNMAPPED || state_atom != 0 && marked() == Some(true);
            found.push(window);
        }
    }
    Some(if shown { found } else { Vec::new() })
}

/// Whether the X server has a window of the process. A game with a Wayland window of its own has none.
pub fn has_x_window(pid: u32) -> bool {
    let look = || {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        windows_of(&connection, root, pid)
    };
    look().is_some_and(|windows| !windows.is_empty())
}

impl Drop for GameKeys {
    fn drop(&mut self) {
        let shared = &self.shared;
        let mut state = shared.state.lock().unwrap();
        state.ended = true;
        shared.end_writing(&mut state);
        shared.release(&mut state);
        // Wakes up the thread that listens. The message goes to a window of our own.
        crate::keys::wake(&shared.connection, shared.root);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::keys::Grabber;
    use std::{
        cell::RefCell,
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        sync::mpsc::Receiver,
    };
    use x11rb::{
        protocol::xproto::{CreateWindowAux, PropMode},
        wrapper::ConnectionExt as _,
    };

    const GAME: u32 = 1234;
    /// Names of keys in X.
    pub const DELETE: u32 = 0xffff;
    const END: u32 = 0xff57;

    fn key(id: u32, keys: &[u8]) -> LuaKeys {
        LuaKeys { id, keys: keys.to_vec() }
    }

    /// An X server of its own, with the program that people use to press keys from scripts.
    pub struct Server {
        child: Child,
        pub display: String,
        /// The programs in it.
        pub x: RustConnection,
        pub root: Window,
        told: (Sender<u32>, Receiver<u32>),
        /// Codes of the keys whose release windows got last.
        released: RefCell<Vec<u8>>,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Server {
        pub fn start() -> Option<Self> {
            let server = Command::new("xdotool").arg("version").output().and_then(|_| {
                Command::new("Xvfb")
                    .args(["-displayfd", "1", "-screen", "0", "1280x800x24", "-nolisten", "tcp"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
            });
            let Ok(mut child) = server else {
                // Nobody would notice there that the keys are not tested.
                assert!(std::env::var_os("CI").is_none(), "Xvfb or xdotool is missing");
                eprintln!("skipped: Xvfb or xdotool is missing");
                return None;
            };
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
            let display = format!(":{}", line.trim());
            let (x, screen) = x11rb::connect(Some(&display)).unwrap();
            let root = x.setup().roots[screen].root;
            Some(Self { child, display, x, root, told: channel(), released: RefCell::default() })
        }

        /// A window with the focus.
        pub fn window(&self, pid: Option<u32>) -> Window {
            let window = self.x.generate_id().unwrap();
            let mask = EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::EXPOSURE | EventMask::FOCUS_CHANGE;
            let events = CreateWindowAux::new().event_mask(mask);
            let kind = WindowClass::INPUT_OUTPUT;
            self.x.create_window(0, window, self.root, 0, 0, 99, 99, 0, kind, 0, &events).unwrap();
            if let Some(pid) = pid {
                let atom = self.x.intern_atom(false, b"_NET_WM_PID").unwrap().reply().unwrap().atom;
                self.x.change_property32(PropMode::REPLACE, window, atom, AtomEnum::CARDINAL, &[pid]).unwrap();
            }
            self.x.map_window(window).unwrap().check().unwrap();
            while !matches!(self.x.wait_for_event().unwrap(), Event::Expose(_)) {}
            self.focus(window);
            window
        }

        fn code(&self, letter: char) -> u8 {
            codes_of(&self.x, &[u32::from(letter)]).unwrap()[0]
        }

        pub fn focus(&self, window: Window) {
            self.x.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME).unwrap().check().unwrap();
        }

        fn keys(&self) -> GameKeys {
            let sender = self.told.0.clone();
            GameKeys::start(Some(&self.display), GAME, move |id| sender.send(id).unwrap()).unwrap()
        }

        /// Presses keys, and returns those that Stopar was told about and the numbers of those that windows got:
        /// how many were pressed and released.
        pub fn press(&self, args: &[&str]) -> (Vec<u32>, usize, usize) {
            assert!(Command::new("xdotool").env("DISPLAY", &self.display).args(args).status().unwrap().success());
            let (mut pressed, mut released, mut told) = (0, Vec::new(), Vec::new());
            // Stopar decides about each key first, so the last ones may come later. It is over once nothing has come for
            // a while.
            let mut last = Instant::now();
            while last.elapsed() < Duration::from_millis(150) {
                thread::sleep(Duration::from_millis(5));
                self.x.sync().unwrap();
                while let Some(event) = self.x.poll_for_event().unwrap() {
                    match event {
                        Event::KeyPress(_) => pressed += 1,
                        Event::KeyRelease(key) => released.push(key.detail),
                        _ => continue,
                    }
                    last = Instant::now();
                }
                for id in self.told.1.try_iter() {
                    told.push(id);
                    last = Instant::now();
                }
            }
            let count = released.len();
            *self.released.borrow_mut() = released;
            (told, pressed, count)
        }

        #[track_caller]
        pub fn until(&self, what: &str, mut done: impl FnMut() -> bool) {
            let end = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < end, "{what}");
                thread::sleep(Duration::from_millis(10));
            }
        }

        /// The server does nothing for others meanwhile, so what is taken here for an instant is missing nobody.
        fn alone<T>(&self, run: impl FnOnce() -> T) -> T {
            self.x.grab_server().unwrap().check().unwrap();
            let result = run();
            self.x.ungrab_server().unwrap().check().unwrap();
            result
        }

        /// Waits until Stopar has taken the key from the game, or has given it back. The server lets nobody else take it
        /// meanwhile. By its name in X.
        #[track_caller]
        pub fn until_taken(&self, keysym: u32, taken: bool) {
            let code = codes_of(&self.x, &[keysym]).unwrap()[0];
            let (mode, plain) = (GrabMode::ASYNC, ModMask::from(0u16));
            self.until(if taken { "the key is taken" } else { "the key is free" }, || {
                let is_free = self.alone(|| {
                    let own = self.x.grab_key(false, self.root, plain, code, mode, mode).unwrap().check();
                    if own.is_ok() {
                        self.x.ungrab_key(code, self.root, plain).unwrap().check().unwrap();
                    }
                    own.is_ok()
                });
                is_free != taken
            });
        }

        /// Whether the whole keyboard belongs to somebody, as while a line is open.
        pub fn is_writing(&self) -> bool {
            let mode = GrabMode::ASYNC;
            self.alone(|| {
                let grab = self.x.grab_keyboard(false, self.root, x11rb::CURRENT_TIME, mode, mode).unwrap();
                let is_free = grab.reply().unwrap().status == GrabStatus::SUCCESS;
                if is_free {
                    self.x.ungrab_keyboard(x11rb::CURRENT_TIME).unwrap().check().unwrap();
                }
                !is_free
            })
        }
    }

    #[test]
    fn keys_of_the_player_do_not_reach_the_game() {
        let Some(x) = Server::start() else { return };
        x.window(Some(GAME));
        let player = x.keys();
        assert!(player.set(&[key(7, &[0x24]), key(8, &[0x23])], &[]) && !player.is_everywhere());
        let (told, pressed, _) = x.press(&["key", "Home", "End", "a"]);
        assert_eq!((told, pressed), (vec![7, 8], 1), "only the letter reaches the game");
        // Held for a second, which is one press however often it repeats.
        let (told, pressed, _) = x.press(&["keydown", "Home", "sleep", "1", "keyup", "Home"]);
        assert_eq!((told, pressed), (vec![7], 0));
        // What the player lets go of meanwhile does not stay pressed in the game, also when the key repeats already.
        for time in ["0.1", "1"] {
            let args = ["keydown", "w", "keydown", "Home", "sleep", time, "keyup", "w", "sleep", time, "keyup", "Home"];
            let (told, pressed, _) = x.press(&args);
            assert_eq!((told, pressed), (vec![7], 1), "{time}");
            assert_eq!(x.released.borrow()[0], x.code('w'), "{time}");
        }
        // Another one pressed meanwhile counts for the game, and the other one of the player for the search.
        assert_eq!(x.press(&["keydown", "Home", "key", "j", "keyup", "Home"]).1, 1);
        let (told, pressed, _) = x.press(&["keydown", "Home", "key", "End", "keyup", "Home"]);
        assert_eq!((told, pressed), (vec![7, 8], 0));
        // After the search they belong to the game again. Those for Lua reach both.
        drop(player);
        assert_eq!(x.press(&["key", "Home"]), (vec![], 1, 1));
        let sender = x.told.0.clone();
        let lua = Grabber::on(Some(&x.display), Box::new(move |id| sender.send(id).unwrap())).unwrap();
        assert!(lua.set(&[key(7, &[0x24])]).is_empty());
        let (told, pressed, _) = x.press(&["key", "Home"]);
        assert_eq!((told, pressed), (vec![7], 1));
    }

    /// Whoever runs or crouches holds another key.
    #[test]
    fn keys_work_with_shift_ctrl_and_alt_held() {
        let Some(x) = Server::start() else { return };
        x.window(Some(GAME));
        let player = x.keys();
        assert!(player.set(&[key(7, &[0x24]), key(8, &[0x23])], &[]));
        for held in [&["Shift_L"][..], &["Control_L"], &["Alt_L"], &["Shift_L", "Control_L", "Alt_L"]] {
            let mut args = Vec::new();
            held.iter().for_each(|k| args.extend(["keydown", k]));
            args.extend(["key", "Home", "key", "End"]);
            held.iter().for_each(|k| args.extend(["keyup", k]));
            let (told, pressed, _) = x.press(&args);
            assert_eq!((told, pressed), (vec![7, 8], held.len()), "{held:?}");
        }
        // One with a modifier is still another key than the one without.
        assert!(player.set(&[key(1, &[0x74]), key(2, &[0x10, 0x74])], &[]));
        for (args, id) in [
            (&["key", "F5"][..], 1),
            (&["key", "shift+F5"], 2),
            (&["key", "ctrl+F5"], 1),
            (&["key", "ctrl+shift+F5"], 2),
        ] {
            assert_eq!(x.press(args).0, [id], "{args:?}");
        }
    }

    /// For example a desktop, which has its shortcuts everywhere.
    #[test]
    fn a_shortcut_of_another_program_leaves_the_plain_key_alone() {
        for knows_window in [true, false] {
            let Some(x) = Server::start() else { return };
            x.window(knows_window.then_some(GAME));
            let desktop = Grabber::on(Some(&x.display), Box::new(|_| {})).unwrap();
            assert!(desktop.set(&[key(1, &[0x11, 0x24])]).is_empty());
            let player = x.keys();
            assert!(player.set(&[key(7, &[0x24]), key(8, &[0x23])], &[]), "{knows_window}");
            assert_eq!(player.is_everywhere(), !knows_window);
            assert_eq!(x.press(&["key", "Home", "shift+Home", "End"]).0, [7, 7, 8]);
            // The key itself is another thing. After that, others can be chosen.
            drop(desktop);
            let desktop = Grabber::on(Some(&x.display), Box::new(|_| {})).unwrap();
            player.set(&[], &[]);
            assert!(desktop.set(&[key(1, &[0x24])]).is_empty());
            assert!(!player.set(&[key(7, &[0x24]), key(8, &[0x23])], &[]));
            assert!(x.press(&["key", "End"]).0.is_empty(), "both or none");
            assert!(player.set(&[key(7, &[0x77]), key(8, &[0x78])], &[]));
            assert_eq!(x.press(&["key", "F8", "F9"]).0, [7, 8]);
            // Combinations of scripts are left to them.
            assert!(player.set(&[key(7, &[0x77]), key(8, &[0x78])], &[key(0, &[0x11, 0x77])]));
            let (told, pressed, _) = x.press(&["key", "ctrl+F8"]);
            assert_eq!((told, pressed), (vec![], 2));
        }
    }

    #[test]
    fn keys_count_only_in_the_game() {
        let Some(x) = Server::start() else { return };
        let other = x.window(Some(GAME + 1));
        let player = x.keys();
        assert!(player.set(&[key(7, &[0x24]), key(8, &[0x23])], &[]));
        // Nothing says which window is that of the game.
        assert!(player.is_everywhere());
        assert_eq!(x.press(&["key", "Home"]).0, [7]);
        // Once it appears, other programs have their keys back.
        let game = x.window(Some(GAME));
        x.until("the window is known", || !player.is_everywhere());
        x.focus(other);
        assert_eq!(x.press(&["key", "Home", "End"]), (vec![], 2, 2));
        x.focus(game);
        x.until_taken(END, true);
        let (told, pressed, _) = x.press(&["key", "Home", "End"]);
        assert_eq!((told, pressed), (vec![7, 8], 0));
        // A new window of the game, for example for the whole screen.
        x.x.destroy_window(game).unwrap().check().unwrap();
        x.focus(other);
        x.until_taken(END, false);
        x.window(Some(GAME));
        x.until_taken(END, true);
        let (told, pressed, _) = x.press(&["key", "End"]);
        assert_eq!((told, pressed), (vec![8], 0));
    }

    fn writing(x: &Server) -> (GameKeys, Receiver<Told>) {
        let (sender, told) = channel();
        let keys = GameKeys::start_writing(Some(&x.display), GAME, move |t| sender.send(t).unwrap()).unwrap();
        assert!(keys.set(&[key(1, &[0x2e])], &[]) && keys.knows_game());
        (keys, told)
    }

    fn codes(told: &Receiver<Told>) -> Vec<u8> {
        let code = |told| if let Told::Written { code, .. } = told { Some(code) } else { None };
        told.try_iter().filter_map(code).collect()
    }

    #[test]
    fn what_is_written_does_not_reach_the_game() {
        let Some(x) = Server::start() else { return };
        x.window(Some(GAME));
        let (keys, told) = writing(&x);
        assert_eq!(x.press(&["key", "a"]).1, 1, "the line is not open");
        // The letters come in the same moment as the key that opens the line.
        let (_, pressed, released) = x.press(&["key", "--delay", "0", "Delete", "h", "i", "Return"]);
        assert_eq!((pressed, released), (0, 0));
        assert_eq!(told.recv().unwrap(), Told::Pressed(1));
        assert_eq!(codes(&told), [x.code('h'), x.code('i'), codes_of(&x.x, &[0xff0d]).unwrap()[0]]);
        // Until the key that closes it is up, the game gets nothing of it.
        let (_, pressed, _) = x.press(&["keydown", "Escape"]);
        keys.stop_writing();
        assert_eq!((pressed, codes(&told).len()), (0, 1));
        assert_eq!(x.press(&["sleep", "1", "keyup", "Escape"]), (vec![], 0, 0));
        assert_eq!(x.press(&["key", "b"]), (vec![], 1, 1));
        assert!(told.try_iter().next().is_none());
    }

    #[test]
    fn held_keys_do_not_stay_down_in_the_game() {
        let Some(x) = Server::start() else { return };
        x.window(Some(GAME));
        let (keys, told) = writing(&x);
        let (w, enter) = (x.code('w'), codes_of(&x.x, &[0xff0d]).unwrap()[0]);
        x.press(&["keydown", "w", "keydown", "Return"]);
        x.press(&["key", "Delete"]);
        // The game learns at once that they are up.
        let released = x.released.borrow().clone();
        assert!(released.contains(&w) && released.contains(&enter), "{released:?}");
        // They go on repeating, but they were not pressed for the line. That counts only from the next press on.
        let (_, pressed, _) = x.press(&["sleep", "1"]);
        assert_eq!((pressed, codes(&told)), (0, vec![]));
        x.press(&["keyup", "Return", "key", "Return"]);
        assert_eq!(codes(&told), [enter]);
        // Whoever still holds a key after that goes on running.
        keys.stop_writing();
        assert!(x.press(&["sleep", "0.1"]).1 >= 1);
        x.press(&["keyup", "w"]);
        assert_eq!(*x.released.borrow(), [w]);
    }

    #[test]
    fn the_keyboard_is_free_when_the_game_is_not_in_front() {
        let Some(x) = Server::start() else { return };
        let game = x.window(Some(GAME));
        let other = x.window(Some(GAME + 1));
        let (keys, told) = writing(&x);
        // The key belongs to the other program there.
        assert_eq!(x.press(&["key", "Delete"]).1, 1);
        assert!(told.try_recv().is_err() && keys.place().is_none());
        x.focus(game);
        x.until_taken(DELETE, true);
        let place = keys.place().unwrap();
        assert_eq!((place.x, place.y, place.width, place.height), (0, 0, 99, 99));
        assert_eq!(x.press(&["key", "Delete"]).1, 0);
        x.focus(other);
        x.until("the keyboard is free", || !x.is_writing());
        assert_eq!(x.press(&["key", "a"]).1, 1);
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [Told::Pressed(1), Told::Closed]);
        // The game ends in the middle of writing.
        x.focus(game);
        x.until_taken(DELETE, true);
        assert_eq!(x.press(&["key", "Delete"]).1, 0);
        x.x.destroy_window(game).unwrap().check().unwrap();
        x.focus(other);
        x.until("the keyboard is free", || !x.is_writing());
        assert_eq!(x.press(&["key", "a"]).1, 1);
        // Stopar ends.
        x.until_taken(DELETE, false);
        let game = x.window(Some(GAME));
        x.focus(game);
        x.until_taken(DELETE, true);
        assert_eq!(x.press(&["key", "Delete"]).1, 0);
        drop(keys);
        assert_eq!(x.press(&["key", "Delete", "a"]).1, 2);
    }
}
