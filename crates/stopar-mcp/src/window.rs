//! The connection to the window. It is made with the first call, and again after the window has closed it.

use std::{
    collections::HashMap,
    io,
    net::Shutdown,
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use stopar_agent::{FromWindow, ToWindow, Tool, VERSION, connect, receive, send};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

const NOBODY: &str = "Stopar does not let agents in now. Either it is not running, or the access is off. Ask the user \
                      to start Stopar, open the game there (Ctrl P), and turn on “Agents” in the title bar. Then try \
                      again.";
const HANDSHAKE: Duration = Duration::from_secs(10);

/// Calls that wait for an answer; `None` once the connection has ended.
type Waiting = Arc<Mutex<Option<HashMap<u32, UnboundedSender<FromWindow>>>>>;

struct Link {
    stream: Mutex<UnixStream>,
    waiting: Waiting,
}

impl Link {
    fn open(runtime: Option<PathBuf>, name: String) -> Result<Self, String> {
        let runtime = runtime.ok_or("XDG_RUNTIME_DIR is not set, so Stopar cannot be reached.")?;
        let failed = |e: io::Error| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => NOBODY.to_owned(),
            _ => format!("Stopar cannot be reached: {e}"),
        };
        let mut stream = connect(&runtime).map_err(failed)?;
        let welcome = || -> io::Result<FromWindow> {
            stream.set_read_timeout(Some(HANDSHAKE))?;
            stream.set_write_timeout(Some(HANDSHAKE))?;
            send(&mut stream, &ToWindow::Hello { version: VERSION, name })?;
            let welcome = receive(&mut stream)?;
            stream.set_read_timeout(None)?;
            Ok(welcome)
        };
        match { welcome }() {
            Ok(FromWindow::Welcome) => {}
            Ok(FromWindow::Refused { why }) => return Err(why),
            Ok(_) => return Err("Stopar answers in another way than expected. Use the same version of both.".into()),
            Err(e) => return Err(failed(e)),
        }
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        let (shared, mut from) = (waiting.clone(), stream.try_clone().map_err(failed)?);
        let read = move || {
            while let Ok(message) = receive::<FromWindow>(&mut from) {
                let (id, last) = match &message {
                    FromWindow::Progress { id, .. } => (*id, false),
                    FromWindow::Answer { id, .. } => (*id, true),
                    _ => break,
                };
                let mut waiting = shared.lock().unwrap();
                let Some(waiting) = waiting.as_mut() else { break };
                if let Some(to) = waiting.get(&id) {
                    let _ = to.send(message);
                }
                if last {
                    waiting.remove(&id);
                }
            }
            // Those who wait learn it from their closed channels.
            *shared.lock().unwrap() = None;
            let _ = from.shutdown(Shutdown::Both);
        };
        thread::Builder::new().name("window".into()).spawn(read).map_err(failed)?;
        Ok(Self { stream: Mutex::new(stream), waiting })
    }

    fn is_open(&self) -> bool {
        self.waiting.lock().unwrap().is_some()
    }

    fn send(&self, message: &ToWindow) -> io::Result<()> {
        let mut stream = self.stream.lock().unwrap();
        let sent = send(&mut *stream, message);
        if sent.as_ref().is_err_and(|e| e.kind() != io::ErrorKind::InvalidInput) {
            let _ = stream.shutdown(Shutdown::Both);
        }
        sent
    }
}

pub struct Windows {
    runtime: Option<PathBuf>,
    /// The link and the number of the next call.
    link: tokio::sync::Mutex<(Option<Arc<Link>>, u32)>,
}

impl Windows {
    pub fn new(runtime: Option<PathBuf>) -> Self {
        Self { runtime, link: tokio::sync::Mutex::new((None, 0)) }
    }

    /// Sends a call to the window, connecting first if needed. `name` is how the agent calls itself.
    pub async fn call(&self, name: String, tool: Tool) -> Result<Call, String> {
        let mut guard = self.link.lock().await;
        let link = match guard.0.as_ref().filter(|link| link.is_open()) {
            Some(link) => link.clone(),
            None => {
                let runtime = self.runtime.clone();
                let opened = tokio::task::spawn_blocking(move || Link::open(runtime, name)).await;
                let link = Arc::new(opened.map_err(|e| e.to_string())??);
                guard.0 = Some(link.clone());
                link
            }
        };
        guard.1 = guard.1.wrapping_add(1);
        let id = guard.1;
        let (to, answers) = unbounded_channel();
        if let Some(waiting) = link.waiting.lock().unwrap().as_mut() {
            waiting.insert(id, to);
        }
        let call = Call { id, link, answers };
        // A window that has just closed the connection shows up as the end of the answers.
        match call.link.send(&ToWindow::Call { id, tool }) {
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => Err(e.to_string()),
            _ => Ok(call),
        }
    }
}

/// A call that waits for its answer. Dropping it earlier cancels it.
pub struct Call {
    id: u32,
    link: Arc<Link>,
    answers: UnboundedReceiver<FromWindow>,
}

impl Call {
    /// `None` when the connection has ended.
    pub async fn next(&mut self) -> Option<FromWindow> {
        self.answers.recv().await
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let unfinished = self.link.waiting.lock().unwrap().as_mut().is_some_and(|w| w.remove(&self.id).is_some());
        if unfinished {
            let _ = self.link.send(&ToWindow::Cancel { id: self.id });
        }
    }
}
