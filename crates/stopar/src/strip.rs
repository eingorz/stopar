//! The strip above the game: what the agent wants, how the search goes, and a line to write to the agent, so that the
//! player need not leave the game.
//!
//! It is a window of the X server that no window manager touches, above the one of the game. Nothing is added to the
//! game. It has no place for the pointer, so clicks go to the game, and it never has the focus. It is there only while
//! the game has the focus and there is something to say, because a window above a game on the whole screen makes the
//! desktop draw both together.
//!
//! All of it runs on a thread of its own, so it goes on when the window of Stopar is hidden or busy.

mod draw;
mod typing;
mod view;

use crate::{
    game_keys::{GameKeys, Place, Told},
    keys::Combination,
    theme::CHANGED,
};
use draw::{Painter, Picture, View};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        mpsc::{RecvTimeoutError, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};
use stopar_app::{AgentInfo, Command, Hears, LuaKeys, MOST_WRITTEN, Origin, Remote, Reply, Talk, settings::Corner};
use typing::{Keyboard, Line, Typed};
use view::{Mode, News, READ_FIRST, is_short, view};
use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::{
        shape::{self, ConnectionExt as _},
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ColormapAlloc, ConfigureWindowAux, ConnectionExt,
            CreateGCAux, CreateWindowAux, Gcontext, ImageFormat, PropMode, StackMode, VisualClass, Window, WindowClass,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

/// How often the session is asked while something is shown, and while nothing is.
const BUSY: Duration = Duration::from_millis(100);
const IDLE: Duration = Duration::from_millis(250);
/// The width of the strip and its distance from the edges, in a game that is 1080 pixels high.
const WIDTH: f32 = 400.;
const MARGIN: f32 = 18.;

/// What the window wants from it.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    pub pid: u32,
    /// Opens the line or a question.
    pub key: Combination,
    /// Keys that Lua has.
    pub of_lua: Vec<LuaKeys>,
    pub corner: Corner,
}

enum Input {
    Wanted(Option<Wanted>),
    Told(Told),
    Info(Box<AgentInfo>),
    Failed(String),
    End,
}

/// It goes away when this is dropped.
pub struct Strip {
    to: Sender<Input>,
    wanted: Option<Wanted>,
    answered: Arc<AtomicU32>,
    has_key: Arc<AtomicBool>,
}

impl Strip {
    pub fn start(display: Option<String>, session: Remote) -> Self {
        let (to, from) = channel();
        let (answered, has_key) = (Arc::new(AtomicU32::default()), Arc::new(AtomicBool::default()));
        let (back, done, has) = (to.clone(), answered.clone(), has_key.clone());
        let run = move || {
            let mut runner = Runner::new(display, session, back, (done, has));
            let mut next = Instant::now();
            loop {
                match from.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(Input::End) | Err(RecvTimeoutError::Disconnected) => return,
                    Ok(input) => runner.take(input),
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let now = Instant::now();
                if now >= next {
                    runner.ask(now);
                    next = now + if runner.shows() { BUSY } else { IDLE };
                }
                runner.show(now);
            }
        };
        let _ = thread::Builder::new().name("strip".into()).spawn(run);
        Self { to, wanted: None, answered, has_key }
    }

    /// `None` takes it away.
    pub fn set(&mut self, wanted: Option<Wanted>) {
        if self.wanted != wanted {
            self.wanted = wanted.clone();
            let _ = self.to.send(Input::Wanted(wanted));
        }
    }

    /// Whether it has its key, so that nobody else gets it.
    pub fn has_key(&self) -> bool {
        self.has_key.load(Relaxed)
    }

    /// The number of the question that the player has answered there last.
    pub fn answered(&self) -> u32 {
        self.answered.load(Relaxed)
    }
}

impl Drop for Strip {
    fn drop(&mut self) {
        // Its thread has a sender of its own, so the channel does not close.
        let _ = self.to.send(Input::End);
    }
}

struct Runner {
    display: Option<String>,
    session: Remote,
    to: Sender<Input>,
    answered: Arc<AtomicU32>,
    has_key: Arc<AtomicBool>,
    wanted: Option<Wanted>,
    keys: Option<GameKeys>,
    /// The key could be taken.
    can_write: bool,
    /// What the session knows about that.
    told: Option<Option<String>>,
    /// `None` until the session has told about this game.
    info: Option<AgentInfo>,
    /// Since when an answer of the session is awaited.
    asked: Option<Instant>,
    mode: Mode,
    /// What was typed when the game lost the focus.
    draft: Line,
    keyboard: Option<Keyboard>,
    news: News,
    painter: Option<Painter>,
    above: Option<Above>,
    shown: Option<(View, Place)>,
}

impl Runner {
    fn new(
        display: Option<String>,
        session: Remote,
        to: Sender<Input>,
        (answered, has_key): (Arc<AtomicU32>, Arc<AtomicBool>),
    ) -> Self {
        Self {
            display,
            session,
            to,
            answered,
            has_key,
            wanted: None,
            keys: None,
            can_write: false,
            told: None,
            info: None,
            asked: None,
            mode: Mode::Game,
            draft: Line::default(),
            keyboard: None,
            news: News::default(),
            painter: None,
            above: None,
            shown: None,
        }
    }

    fn shows(&self) -> bool {
        self.shown.is_some()
    }

    fn take(&mut self, input: Input) {
        let now = Instant::now();
        match input {
            Input::Wanted(wanted) => self.want(wanted),
            Input::Info(info) => {
                self.asked = None;
                if self.wanted.is_some() {
                    // What was before that is not new, only that an agent is there.
                    let talk = Box::new(Talk { with: None, hears: Hears::Nobody, ..(*info.talk).clone() });
                    if self.info.is_none() && info.talk.hears == Hears::Nobody {
                        self.news.nobody_yet();
                    }
                    let before = self.info.take().unwrap_or_else(|| AgentInfo { talk, ..(*info).clone() });
                    self.news.learn(&before, &info, now);
                    self.info = Some(*info);
                    self.follow_question();
                }
            }
            Input::Told(Told::Pressed(_)) => self.open(),
            Input::Told(Told::Written { code, state }) => self.type_key(code, state, now),
            Input::Told(Told::Closed) => {
                if let Mode::Writing(line) = std::mem::take(&mut self.mode) {
                    self.draft = line;
                }
            }
            Input::Failed(text) => self.news.note(text, CHANGED),
            Input::End => {}
        }
    }

    fn want(&mut self, wanted: Option<Wanted>) {
        let same_game = |w: &Wanted| self.wanted.as_ref().is_some_and(|old| old.pid == w.pid);
        if !wanted.as_ref().is_some_and(same_game) {
            // Gives the keyboard back, too.
            self.keys = None;
            (self.mode, self.draft, self.news) = (Mode::Game, Line::default(), News::default());
            self.info = None;
        }
        self.can_write = false;
        if let Some(wanted) = &wanted {
            if self.keys.is_none() {
                let to = self.to.clone();
                let told = move |told| drop(to.send(Input::Told(told)));
                self.keys = GameKeys::start_writing(self.display.as_deref(), wanted.pid, told);
            }
            let key = LuaKeys { id: 0, keys: wanted.key.numbers() };
            let of_lua = wanted.of_lua.iter().any(|k| Combination::of(&k.keys) == Some(wanted.key));
            self.can_write = self.keys.as_ref().is_some_and(|keys| match of_lua {
                // Nothing is taken, but the strip can still be read.
                true => !keys.set(&[], &[]),
                false => keys.set(&[key], &wanted.of_lua),
            });
        }
        self.wanted = wanted;
        self.tell_key();
        self.has_key.store(self.can_write, Relaxed);
    }

    /// Tells the session whether the player can write.
    fn tell_key(&mut self) {
        let reached = self.keys.as_ref().is_some_and(GameKeys::knows_game);
        let key = self.wanted.as_ref().filter(|_| self.can_write && reached).map(|w| w.key.text());
        if self.told.as_ref() != Some(&key) {
            self.told = Some(key.clone());
            self.session.send(Origin::User, Command::AgentStrip(key), |_| {});
        }
    }

    /// Asks the session how things are.
    fn ask(&mut self, now: Instant) {
        // A window of the game may have come or gone.
        self.tell_key();
        // One at a time. After the end of the session, no answer comes.
        if self.wanted.is_none() || self.asked.is_some_and(|at| now < at + Duration::from_secs(5)) {
            return;
        }
        self.asked = Some(now);
        let to = self.to.clone();
        self.session.send(Origin::User, Command::AgentInfo, move |reply| {
            if let Ok(Reply::Agents(info)) = reply {
                let _ = to.send(Input::Info(Box::new(info)));
            }
        });
    }

    fn send(&self, command: Command) {
        let to = self.to.clone();
        self.session.send(Origin::User, command, move |reply| {
            if let Err(e) = reply {
                let _ = to.send(Input::Failed(crate::window::sentence(&e.to_string())));
            }
        });
    }

    /// The player has pressed the key, and the keyboard is ours.
    fn open(&mut self) {
        self.keyboard = Keyboard::new(self.display.as_deref());
        let question = self.info.as_ref().and_then(|info| info.question.clone());
        let question = question.filter(|q| is_short(q) && q.id != self.answered.load(Relaxed));
        self.mode = match question {
            Some(question) => Mode::Asking { question: Box::new(question), since: None },
            None => Mode::Writing(std::mem::take(&mut self.draft)),
        };
        if self.keyboard.is_none() {
            // Nobody could type, nor close it.
            self.close();
            self.news.note("The keyboard cannot be read here. Use the window of Stopar.", CHANGED);
        }
    }

    fn close(&mut self) {
        self.mode = Mode::Game;
        if let Some(keys) = &self.keys {
            keys.stop_writing();
        }
    }

    fn type_key(&mut self, code: u8, state: u16, now: Instant) {
        let Some(keyboard) = &mut self.keyboard else { return };
        let typed = keyboard.read(code, state);
        match &mut self.mode {
            Mode::Game => {}
            Mode::Writing(line) => match typed {
                Typed::Enter => {
                    let text = std::mem::take(&mut line.text);
                    self.close();
                    if !text.trim().is_empty() {
                        self.send(Command::TellAgent { text });
                    }
                }
                Typed::Escape => self.close(),
                typed => line.edit(&typed, MOST_WRITTEN),
            },
            Mode::Asking { question, since } => {
                // The one that is answered is the one on the screen, whatever the session has now.
                let id = question.id;
                let allow = match typed {
                    Typed::Enter if since.is_some_and(|since| now >= since + READ_FIRST) => true,
                    Typed::Escape => false,
                    _ => return,
                };
                self.answered.store(id, Relaxed);
                self.close();
                self.send(Command::AnswerAgent { id, allow, reason: String::new() });
            }
        }
    }

    /// The question on the screen may be over, or the value that is there now is another one.
    fn follow_question(&mut self) {
        let Mode::Asking { question, .. } = &mut self.mode else { return };
        match self.info.as_ref().and_then(|info| info.question.as_ref()) {
            // What is promised stays the same under one number. See `refresh_question` in the session.
            Some(current) if current.id == question.id => **question = current.clone(),
            _ => {
                self.close();
                self.news.note("That question is over, and nothing has changed through it here.", CHANGED);
            }
        }
    }

    fn show(&mut self, now: Instant) {
        let write = self.wanted.as_ref().filter(|_| self.can_write).map(|w| w.key.text());
        let info = self.info.as_ref().filter(|_| self.wanted.is_some());
        let wanted = info.and_then(|info| view(info, &self.mode, &self.news, write.as_deref(), now));
        // Where the game is has to be asked only when there is something to show.
        let place = wanted.as_ref().and_then(|_| self.keys.as_ref()?.place());
        let (Some(view), Some(place)) = (wanted, place) else {
            if self.shown.take().is_some()
                && let Some(above) = &mut self.above
            {
                above.hide();
            }
            return;
        };
        self.news.seen(now);
        if self.shown.as_ref().is_some_and(|(old, at)| *old == view && *at == place) {
            return;
        }
        let scale = (place.height as f32 / 1080.).clamp(1., 3.);
        let margin = (MARGIN * scale).min(place.width as f32 / 20.);
        let width = (WIDTH * scale).min(place.width as f32 - 2. * margin);
        let picture = self.painter.get_or_insert_with(Painter::new).paint(&view, width, scale);
        if self.above.is_none() {
            self.above = Above::new(self.display.as_deref());
        }
        let corner = self.wanted.as_ref().map(|w| w.corner).unwrap_or_default();
        let fits = picture.height as f32 + margin <= place.height as f32;
        let drawn = self.above.as_mut().is_some_and(|above| above.draw(&picture, place, corner, margin as i32));
        if !drawn {
            // For example because the X server has ended the connection. Another one is tried next time.
            self.above = None;
            return;
        }
        if let Mode::Asking { since: since @ None, .. } = &mut self.mode
            && fits
        {
            *since = Some(now);
        }
        self.shown = Some((view, place));
    }
}

/// The window above the game.
struct Above {
    connection: RustConnection,
    window: Window,
    graphics: Gcontext,
    depth: u8,
    mapped: bool,
}

impl Above {
    fn new(display: Option<&str>) -> Option<Self> {
        let (connection, screen) = x11rb::connect(display).ok()?;
        let screen = connection.setup().roots.get(screen)?.clone();
        // With transparency if the server has it.
        let visual = screen.allowed_depths.iter().filter(|d| d.depth == 32).find_map(|d| {
            let visual = d.visuals.iter().find(|v| v.class == VisualClass::TRUE_COLOR)?;
            Some((32, visual.visual_id))
        });
        let (depth, visual) = visual.unwrap_or((screen.root_depth, screen.root_visual));
        let ids = || connection.generate_id().ok();
        let (window, graphics, colors) = (ids()?, ids()?, ids()?);
        connection.create_colormap(ColormapAlloc::NONE, colors, screen.root, visual).ok()?;
        let aux = CreateWindowAux::new().override_redirect(1).colormap(colors).border_pixel(0).background_pixel(0);
        let class = WindowClass::INPUT_OUTPUT;
        let created = connection.create_window(depth, window, screen.root, 0, 0, 1, 1, 0, class, visual, &aux);
        created.ok()?.check().ok()?;
        connection.create_gc(graphics, window, &CreateGCAux::new()).ok()?;
        // Nothing in it takes the pointer.
        let (set, input) = (shape::SO::SET, shape::SK::INPUT);
        connection.shape_rectangles(set, input, ClipOrdering::UNSORTED, window, 0, 0, &[]).ok()?.check().ok()?;
        let class = b"stopar-strip\0Stopar\0";
        connection.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, class).ok()?;
        connection
            .change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, b"Stopar above the game")
            .ok()?;
        Some(Self { connection, window, graphics, depth, mapped: false })
    }

    /// `false` when the connection has ended.
    fn draw(&mut self, picture: &Picture, place: Place, corner: Corner, margin: i32) -> bool {
        self.try_draw(picture, place, corner, margin).is_some()
    }

    fn try_draw(&mut self, picture: &Picture, place: Place, corner: Corner, margin: i32) -> Option<()> {
        let c = &self.connection;
        let (w, h) = (u16::try_from(picture.width).ok()?, u16::try_from(picture.height).ok()?);
        let right = place.x + place.width as i32 - i32::from(w) - margin;
        let bottom = place.y + place.height as i32 - i32::from(h) - margin;
        let (x, y) = match corner {
            Corner::TopLeft => (place.x + margin, place.y + margin),
            Corner::TopRight => (right, place.y + margin),
            Corner::BottomLeft => (place.x + margin, bottom),
            Corner::BottomRight => (right, bottom),
        };
        // As its background, the server draws it again by itself whenever that is needed.
        let pixmap = c.generate_id().ok()?;
        c.create_pixmap(self.depth, pixmap, self.window, w, h).ok()?;
        let bytes: Vec<u8> = picture.pixels.iter().flat_map(|pixel| pixel.to_ne_bytes()).collect();
        let line = usize::from(w) * 4;
        let rows = ((c.maximum_request_bytes().min(1 << 20) - 64) / line).max(1);
        for (i, part) in bytes.chunks(rows * line).enumerate() {
            let (top, high) = ((i * rows) as i16, (part.len() / line) as u16);
            let format = ImageFormat::Z_PIXMAP;
            c.put_image(format, pixmap, self.graphics, w, high, 0, top, 0, self.depth, part).ok()?;
        }
        let back = ChangeWindowAttributesAux::new().background_pixmap(pixmap);
        c.change_window_attributes(self.window, &back).ok()?;
        let at = ConfigureWindowAux::new().x(x).y(y).width(u32::from(w)).height(u32::from(h));
        c.configure_window(self.window, &at.stack_mode(StackMode::ABOVE)).ok()?;
        c.clear_area(false, self.window, 0, 0, 0, 0).ok()?;
        c.free_pixmap(pixmap).ok()?;
        if !self.mapped {
            c.map_window(self.window).ok()?;
            self.mapped = true;
        }
        c.sync().ok()
    }

    fn hide(&mut self) {
        self.mapped = false;
        let _ = self.connection.unmap_window(self.window);
        let _ = self.connection.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game_keys::tests::Server;
    use std::{os::unix::net::UnixStream, path::PathBuf};
    use stopar_agent::{FromWindow, ToWindow, Tool, VERSION, connect, receive, send};
    use stopar_app::{AgentChange, Config, Fields, ValueKind, Worker, core::Kind};
    use x11rb::protocol::xproto::MapState;

    struct Player {
        x: Server,
        worker: Worker,
        runtime: PathBuf,
        game: Window,
        strip: Strip,
    }

    impl Player {
        /// This process is the game, with a window on a server of its own.
        fn new(name: &str) -> Option<Self> {
            let x = Server::start()?;
            let runtime = stopar_testprogs::run::dir().join(name);
            std::fs::create_dir_all(&runtime).unwrap();
            let config = Config {
                runtime: Some(runtime.clone()),
                allowed_scripts: None,
                scratch: runtime.join("scan"),
                paths: runtime.join("paths"),
                ..Config::default()
            };
            let worker = Worker::start(config);
            let pid = std::process::id();
            let game = x.window(Some(pid));
            let size = ConfigureWindowAux::new().width(1280).height(720);
            x.x.configure_window(game, &size).unwrap().check().unwrap();
            let strip = Strip::start(Some(x.display.clone()), worker.sender());
            let mut player = Self { x, worker, runtime, game, strip };
            player.ask(Command::Attach { pid: pid as i32 });
            player.ask(Command::AllowAgents { on: true });
            let key = Combination::of(&[0x2e]).unwrap();
            player.strip.set(Some(Wanted { pid, key, of_lua: Vec::new(), corner: Corner::TopRight }));
            player.until("the strip has its key", |p| p.strip.has_key());
            Some(player)
        }

        fn ask(&self, command: Command) -> Reply {
            let (sender, reply) = channel();
            self.worker.send(Origin::User, command, move |r| sender.send(r).unwrap());
            reply.recv_timeout(Duration::from_secs(20)).unwrap().unwrap()
        }

        fn info(&self) -> AgentInfo {
            let Reply::Agents(info) = self.ask(Command::AgentInfo) else { panic!() };
            info
        }

        #[track_caller]
        fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
            let end = Instant::now() + Duration::from_secs(10);
            while !done(self) {
                assert!(Instant::now() < end, "{what}");
                thread::sleep(Duration::from_millis(20));
            }
        }

        /// The strip, if it is there.
        fn window(&self) -> Option<Window> {
            let all = self.x.x.query_tree(self.x.root).unwrap().reply().unwrap().children;
            let is_shown = |window: &Window| {
                let about = self.x.x.get_window_attributes(*window).unwrap().reply();
                about.is_ok_and(|a| a.map_state == MapState::VIEWABLE && a.override_redirect)
            };
            all.into_iter().find(is_shown)
        }

        fn agent(&self) -> UnixStream {
            let mut stream = connect(&self.runtime).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            send(&mut stream, &ToWindow::Hello { version: VERSION, name: "Claude Code".into() }).unwrap();
            assert_eq!(receive::<FromWindow>(&mut stream).unwrap(), FromWindow::Welcome);
            stream
        }
    }

    fn call(agent: &mut UnixStream, id: u32, tool: &str, args: &str) {
        let tool = Tool::parse(tool, args.parse().unwrap()).unwrap();
        send(agent, &ToWindow::Call { id, tool }).unwrap();
    }

    fn answer(agent: &mut UnixStream) -> String {
        loop {
            if let FromWindow::Answer { result, .. } = receive(agent).unwrap() {
                return result.map_or_else(|e| e, |v| v.to_string());
            }
        }
    }

    #[test]
    fn the_player_writes_to_the_agent_above_the_game() {
        let Some(player) = Player::new("strip-talk") else { return };
        player.until("it says that nobody has called yet", |p| p.window().is_some());
        let mut agent = player.agent();
        call(&mut agent, 1, "wait_for_player", "{}");
        player.until("the strip", |p| p.window().is_some());
        // It is above the game and takes neither the pointer nor the focus.
        let strip = player.window().unwrap();
        let all = player.x.x.query_tree(player.x.root).unwrap().reply().unwrap().children;
        let at = |window| all.iter().position(|w| *w == window).unwrap();
        assert!(at(strip) > at(player.game));
        let input = player.x.x.shape_get_rectangles(strip, shape::SK::INPUT).unwrap().reply().unwrap();
        assert!(input.rectangles.is_empty());
        assert_eq!(player.x.x.get_input_focus().unwrap().reply().unwrap().focus, player.game);

        player.x.press(&["key", "Delete"]);
        let (_, pressed, _) = player.x.press(&["type", "--delay", "20", "my ammo"]);
        player.x.press(&["key", "Return"]);
        assert_eq!(pressed, 0);
        let said = answer(&mut agent);
        assert!(said.contains("my ammo"), "{said}");
        // What was typed stays when the game loses the focus, and Escape throws it away.
        player.until("the keyboard", |p| p.x.press(&["key", "b"]).1 == 1);
        player.x.press(&["key", "Delete", "x"]);
        let other = player.x.window(Some(1));
        player.until("the strip goes with the game", |p| p.window().is_none());
        assert_eq!(player.x.press(&["key", "y"]).1, 1);
        player.x.focus(player.game);
        player.x.press(&["key", "Delete", "z", "Return"]);
        call(&mut agent, 2, "wait_for_player", "{}");
        assert!(answer(&mut agent).contains("\"xz\""));
        player.x.press(&["key", "Delete", "q", "Escape"]);
        player.x.press(&["key", "Delete", "r", "Return"]);
        call(&mut agent, 3, "wait_for_player", "{}");
        assert!(answer(&mut agent).contains("\"r\""));
        player.x.x.destroy_window(other).unwrap();
    }

    #[test]
    fn a_question_is_allowed_only_by_a_key_pressed_after_reading_it() {
        let Some(player) = Player::new("strip-question") else { return };
        let value: &'static mut u32 = Box::leak(Box::new(7));
        let value = &raw mut *value;
        // SAFETY: it is never freed.
        let get = || unsafe { value.read_volatile() };
        let kind = ValueKind::Number(Kind::Bytes4);
        let address = format!("{:X}", value as u64);
        let fields = Fields { description: "Ammo".into(), address: address.clone(), offsets: vec![], kind };
        let Reply::Added(keys) = player.ask(Command::AddEntry { parent: None, fields }) else { panic!() };
        let args = format!(r#"{{"entry": {}, "value": 99}}"#, keys[0].number());
        let mut agent = player.agent();
        let asked = |p: &Player| p.info().question.is_some();

        call(&mut agent, 1, "set_value", &args);
        player.until("the question", asked);
        thread::sleep(Duration::from_millis(600));
        // The keys of the search, and Enter before the question is open, are for the game.
        assert_eq!(player.x.press(&["key", "Home", "End", "Return"]).1, 3);
        assert!(asked(&player));
        // Enter that is held since before, and one that comes at once, are nothing either.
        player.x.press(&["keydown", "Return", "key", "Delete", "sleep", "1.5", "keyup", "Return"]);
        player.x.press(&["key", "Escape"]);
        assert!(answer(&mut agent).contains("refused"));
        assert_eq!(get(), 7);
        player.until("the keyboard", |p| p.x.press(&["key", "b"]).1 == 1);

        let args = args.replace("99", "98");
        call(&mut agent, 2, "set_value", &args);
        player.until("the question", asked);
        thread::sleep(Duration::from_millis(600));
        player.x.press(&["key", "--delay", "0", "Delete", "Return"]);
        assert!(asked(&player) && get() == 7);
        thread::sleep(READ_FIRST + Duration::from_millis(300));
        let question = player.info().question.unwrap();
        player.x.press(&["key", "Return"]);
        assert!(answer(&mut agent).contains("done"));
        assert_eq!((get(), player.strip.answered()), (98, question.id));

        // One that is over while it is on the screen: Enter does not agree to the next one.
        player.until("the keyboard", |p| p.x.press(&["key", "b"]).1 == 1);
        call(&mut agent, 3, "set_value", &args.replace("98", "97"));
        player.until("the question", asked);
        thread::sleep(Duration::from_millis(600));
        player.x.press(&["key", "Delete"]);
        thread::sleep(READ_FIRST + Duration::from_millis(300));
        let id = player.info().question.unwrap().id;
        player.ask(Command::AnswerAgent { id, allow: true, reason: String::new() });
        assert!(answer(&mut agent).contains("done"));
        call(&mut agent, 4, "set_value", &args.replace("98", "1"));
        player.until("the next question", asked);
        player.x.press(&["key", "Return"]);
        thread::sleep(Duration::from_millis(300));
        assert!(asked(&player) && get() == 97);

        // Bytes are only for the window, and the key opens the line instead.
        let id = player.info().question.unwrap().id;
        player.ask(Command::AnswerAgent { id, allow: false, reason: String::new() });
        answer(&mut agent);
        call(&mut agent, 5, "write_bytes", &format!(r#"{{"address": "{address}", "bytes": "05"}}"#));
        player.until("the question", asked);
        assert!(matches!(player.info().question.unwrap().change, AgentChange::Bytes { .. }));
        thread::sleep(Duration::from_millis(600));
        player.x.press(&["key", "Delete"]);
        thread::sleep(READ_FIRST + Duration::from_millis(300));
        player.x.press(&["key", "Return"]);
        thread::sleep(Duration::from_millis(300));
        assert!(asked(&player) && get() == 97);
    }
}
