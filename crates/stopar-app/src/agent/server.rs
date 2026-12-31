//! Threads that talk to `stopar-mcp`: one that waits for connections, one for each of them, and one for each call. All
//! work with the session goes through its queue, where it is left out once the access has ended.

use super::{Access, AgentClient, plain, tools};
use crate::{Session, worker::Message};
use std::{
    collections::HashMap,
    io,
    net::Shutdown,
    os::unix::net::UnixStream,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Sender, channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use stopar_agent::{FromWindow, Listener, Peer, ToWindow, Tool, VERSION, receive, send};

/// Connections that have not introduced themselves yet count too.
const MAX_CONNECTIONS: usize = 8;
/// Calls of one agent at the same time.
const MAX_CALLS: usize = 8;
/// For the first message, and for one that the other side does not take.
const PATIENCE: Duration = Duration::from_secs(5);

pub(super) struct Server {
    listener: Arc<Listener>,
    streams: Arc<Mutex<Streams>>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Streams {
    open: HashMap<u32, UnixStream>,
    ended: bool,
}

impl Server {
    pub fn start(runtime: &Path, run: u64, queue: Sender<Message>) -> io::Result<Self> {
        let listener = Arc::new(Listener::bind(runtime)?);
        let streams = Arc::new(Mutex::new(Streams::default()));
        let (accepting, shared) = (listener.clone(), streams.clone());
        let accept = move || {
            let mut id = 0;
            while let Some((stream, peer)) = accepting.accept() {
                id += 1;
                let Ok(copy) = stream.try_clone() else { continue };
                {
                    let mut streams = shared.lock().unwrap();
                    if streams.ended || streams.open.len() >= MAX_CONNECTIONS {
                        continue;
                    }
                    streams.open.insert(id, copy);
                }
                let (shared, queue) = (shared.clone(), queue.clone());
                let serve = move || {
                    let caller = Caller { access: Access { run, client: Some(id) }, queue };
                    talk(stream, peer, id, caller);
                    if let Some(stream) = shared.lock().unwrap().open.remove(&id) {
                        let _ = stream.shutdown(Shutdown::Both);
                    }
                };
                let _ = thread::Builder::new().name("agent".into()).spawn(serve);
            }
        };
        let thread = Some(thread::Builder::new().name("agents".into()).spawn(accept)?);
        Ok(Self { listener, streams, thread })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.listener.close();
        {
            let mut streams = self.streams.lock().unwrap();
            streams.ended = true;
            streams.open.drain().for_each(|(_, stream)| drop(stream.shutdown(Shutdown::Both)));
        }
        // It holds the listener, and the next one can begin only without it.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Lets a thread work with the session as long as its agent has access.
#[derive(Clone)]
pub(super) struct Caller {
    access: Access,
    queue: Sender<Message>,
}

pub(super) const ENDED: &str = "The user has turned off the access for agents. Ask them whether to go on.";

impl Caller {
    pub fn client(&self) -> u32 {
        self.access.client.unwrap_or_default()
    }

    pub fn with<T: Send + 'static>(&self, work: impl FnOnce(&mut Session) -> T + Send + 'static) -> Result<T, String> {
        let (sender, receiver) = channel();
        let work = move |session: &mut Session| drop(sender.send(work(session)));
        self.queue.send(Message::Agent(self.access, Box::new(work))).map_err(|_| ENDED)?;
        receiver.recv().map_err(|_| ENDED.into())
    }

    /// The same without waiting for it.
    pub fn send(&self, work: impl FnOnce(&mut Session) + Send + 'static) {
        let _ = self.queue.send(Message::Agent(self.access, Box::new(work)));
    }

    /// While it is not among the agents.
    fn stranger(&self) -> Self {
        Self { access: Access { client: None, ..self.access }, queue: self.queue.clone() }
    }
}

/// Where the answer to a call goes.
pub(super) struct Call {
    id: u32,
    cancelled: Arc<AtomicBool>,
    to: Arc<Mutex<UnixStream>>,
}

impl Call {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }

    pub fn progress(&self, share: Option<f32>, text: &str) {
        reply(&self.to, &FromWindow::Progress { id: self.id, share, text: text.into() });
    }
}

fn reply(to: &Mutex<UnixStream>, message: &FromWindow) {
    let mut stream = to.lock().unwrap();
    match send(&mut *stream, message) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
            // Limits of the tools do not let it get this far.
            if let FromWindow::Answer { id, .. } = message {
                let result = Err("The answer is too long, ask for less.".into());
                let _ = send(&mut *stream, &FromWindow::Answer { id: *id, result });
            }
        }
        // Half of a message may be gone, so nothing can follow it.
        Err(_) => drop(stream.shutdown(Shutdown::Both)),
    }
}

fn talk(mut from: UnixStream, peer: Peer, id: u32, caller: Caller) {
    let ready = from.set_read_timeout(Some(PATIENCE)).and(from.set_write_timeout(Some(PATIENCE)));
    let (Ok(()), Ok(to)) = (ready, from.try_clone()) else { return };
    let to = Arc::new(Mutex::new(to));
    let Ok(ToWindow::Hello { version, name }) = receive(&mut from) else { return };
    let refuse = |why: String| reply(&to, &FromWindow::Refused { why });
    if version != VERSION {
        return refuse(
            "stopar-mcp and the window of Stopar are of different versions. Use the same one of both.".into(),
        );
    }
    let name = Some(plain(name.trim(), 40)).filter(|n| !n.is_empty()).unwrap_or_else(|| "An agent".into());
    let client = AgentClient { id, name, pid: peer.pid };
    match caller.stranger().with(move |session| session.agents.join(client)) {
        Ok(Ok(())) => {}
        Ok(Err(why)) | Err(why) => return refuse(why),
    }
    reply(&to, &FromWindow::Welcome);
    let calls: Arc<Mutex<HashMap<u32, Arc<AtomicBool>>>> = Arc::default();
    if from.set_read_timeout(None).is_ok() {
        while let Ok(message) = receive(&mut from) {
            match message {
                ToWindow::Hello { .. } => break,
                ToWindow::Cancel { id } => {
                    if let Some(cancelled) = calls.lock().unwrap().get(&id) {
                        cancelled.store(true, Relaxed);
                    }
                }
                ToWindow::Call { id, tool } => begin(id, tool, &calls, &to, &caller),
            }
        }
    }
    calls.lock().unwrap().values().for_each(|cancelled| cancelled.store(true, Relaxed));
    caller.stranger().send(move |session| session.agent_left(id));
}

fn begin(
    id: u32,
    tool: Tool,
    calls: &Arc<Mutex<HashMap<u32, Arc<AtomicBool>>>>,
    to: &Arc<Mutex<UnixStream>>,
    caller: &Caller,
) {
    let cancelled = Arc::new(AtomicBool::new(false));
    let refused = tool.check().err().or_else(|| {
        let mut calls = calls.lock().unwrap();
        if calls.contains_key(&id) || calls.len() >= MAX_CALLS {
            return Some("Too many calls at once. Wait for the earlier ones.".into());
        }
        calls.insert(id, cancelled.clone());
        None
    });
    if let Some(why) = refused {
        return reply(to, &FromWindow::Answer { id, result: Err(why) });
    }
    let (calls, to, caller) = (calls.clone(), to.clone(), caller.clone());
    let work = move || {
        let call = Call { id, cancelled, to };
        let result = tools::run(&caller, &call, tool);
        calls.lock().unwrap().remove(&id);
        reply(&call.to, &FromWindow::Answer { id, result });
    };
    let _ = thread::Builder::new().name("call".into()).spawn(work);
}
