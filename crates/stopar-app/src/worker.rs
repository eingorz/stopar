//! Runs a session on a thread of its own, so that the window never waits for it.

use crate::{Command, Config, Error, Origin, Reply, Session, agent, script::Prepared};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::mpsc::{Sender, channel},
    thread,
};
use stopar_target::Memory;

pub(crate) type Answer = Box<dyn FnOnce(Result<Reply, Error>) + Send>;
type Opened = Result<(Memory, stopar_helper::Client), Error>;

pub(crate) enum Message {
    Run(Origin, Command, Answer),
    /// The helper has started, or the user has closed the password prompt.
    Attach(Opened, Answer),
    /// A script is to be prepared on another thread.
    Script(Origin, Command, Answer),
    Prepared(Box<Prepared>, Answer),
    /// Work for Lua. It is left out when that Lua has been stopped meanwhile.
    Lua(u64, Box<dyn FnOnce(&mut Session) + Send>),
    /// Work for an AI agent. It is left out when its access has ended meanwhile.
    Agent(agent::Access, Box<dyn FnOnce(&mut Session) + Send>),
    /// The process with Lua has ended, and why if it is worth telling.
    LuaEnded(u64, Option<String>),
    /// The session itself can send messages too, so its queue never closes on its own.
    End,
}

/// Dropping it ends the session, which releases frozen values.
pub struct Worker {
    queue: Sender<Message>,
    helper: PathBuf,
}

/// Sends commands without keeping the session alive.
#[derive(Clone)]
pub struct Remote(Sender<Message>);

impl Remote {
    /// Only for short commands. After the end of the session, nothing happens.
    pub fn send(&self, origin: Origin, command: Command, answer: impl FnOnce(Result<Reply, Error>) + Send + 'static) {
        let _ = self.0.send(Message::Run(origin, command, Box::new(answer)));
    }
}

impl Worker {
    pub fn sender(&self) -> Remote {
        Remote(self.queue.clone())
    }

    pub fn start(config: Config) -> Self {
        let helper = config.helper.clone();
        let (queue, messages) = channel();
        let back = queue.clone();
        thread::Builder::new()
            .name("session".into())
            .spawn(move || {
                let mut session = Session::new(config);
                session.connect(back.clone());
                for message in messages {
                    // A bug in one command must not take the table with unsaved changes along.
                    let guarded = |run: &mut dyn FnMut() -> Result<Reply, Error>| {
                        catch_unwind(AssertUnwindSafe(run)).unwrap_or(Err(Error::Internal))
                    };
                    match message {
                        Message::Run(Origin::User, Command::RunLua { mark, seen, remember }, answer) => {
                            session.run_lua(&mark, &seen, remember, answer);
                        }
                        Message::Run(Origin::User, command @ Command::Freeze { .. }, answer) => {
                            if let Some(answer) = session.toggle_with_lua(&command, answer) {
                                answer(guarded(&mut || session.execute(Origin::User, command.clone())));
                            }
                        }
                        Message::Lua(run, work) => {
                            if session.is_lua(run) {
                                let mut work = Some(work);
                                // Without an answer, the host knows that something went wrong.
                                let _ = guarded(&mut || {
                                    if let Some(work) = work.take() {
                                        work(&mut session);
                                    }
                                    Ok(Reply::Done)
                                });
                            }
                        }
                        Message::Agent(access, work) => {
                            if session.is_agent(access) {
                                let mut work = Some(work);
                                // Without an answer, the thread of the agent knows that something went wrong.
                                let _ = guarded(&mut || {
                                    if let Some(work) = work.take() {
                                        work(&mut session);
                                    }
                                    Ok(Reply::Done)
                                });
                            }
                        }
                        Message::LuaEnded(run, why) => {
                            let _ = guarded(&mut || {
                                session.lua_ended(run, why.clone());
                                Ok(Reply::Done)
                            });
                        }
                        Message::Run(origin, command, answer) => {
                            answer(guarded(&mut || session.execute(origin, command.clone())));
                        }
                        Message::Attach(opened, answer) => {
                            let mut opened = Some(opened);
                            answer(guarded(&mut || session.attach_opened(opened.take().ok_or(Error::Internal)??)));
                        }
                        Message::Script(origin, command, answer) => {
                            let answer = match origin {
                                Origin::User => session.toggle_with_lua(&command, answer),
                                Origin::Lua | Origin::Agent => Some(answer),
                            };
                            let Some(answer) = answer else { continue };
                            let mut job = None;
                            let result = guarded(&mut || {
                                job = session.script_job(origin, &command)?;
                                Ok(Reply::Done)
                            });
                            let Some(job) = job else {
                                answer(result);
                                continue;
                            };
                            let back = back.clone();
                            aside(Box::new(move || {
                                let prepared = catch_unwind(AssertUnwindSafe(|| job.prepare()));
                                match prepared {
                                    Ok(prepared) => drop(back.send(Message::Prepared(Box::new(prepared), answer))),
                                    Err(_) => answer(Err(Error::Internal)),
                                }
                            }));
                        }
                        Message::End => break,
                        Message::Prepared(prepared, answer) => {
                            let mut prepared = Some(prepared);
                            answer(guarded(&mut || session.finish_script(*prepared.take().ok_or(Error::Internal)?)));
                        }
                    }
                }
            })
            .expect("a thread can be started");
        Self { queue, helper }
    }

    /// Runs the command and passes the result to `answer` on another thread. Commands run one after
    /// another, except those that take long and do not need the session.
    pub fn send(&self, origin: Origin, command: Command, answer: impl FnOnce(Result<Reply, Error>) + Send + 'static) {
        let answer: Answer = Box::new(answer);
        match command {
            Command::DescribeProcesses => {
                aside(Box::new(move || answer(Ok(Reply::Descriptions(crate::describe_processes())))))
            }
            Command::FindProgram { program, file } => aside(Box::new(move || {
                answer(Ok(Reply::Descriptions(crate::pointers::find_program(&program, &file))));
            })),
            // Looking for patterns takes long.
            command @ (Command::EnableScript { .. } | Command::DisableScript { .. }) if origin != Origin::Agent => {
                drop(self.queue.send(Message::Script(origin, command, answer)));
            }
            // Lasts until the user enters the password. The session goes on meanwhile.
            Command::AttachWithHelper { pid, privileged } if origin == Origin::User => {
                let (queue, helper) = (self.queue.clone(), self.helper.clone());
                aside(Box::new(move || {
                    let _ = queue.send(Message::Attach(crate::open_with_helper(&helper, pid, privileged), answer));
                }));
            }
            command => drop(self.queue.send(Message::Run(origin, command, answer))),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.queue.send(Message::End);
    }
}

fn aside(run: Box<dyn FnOnce() + Send>) {
    let _ = thread::Builder::new().name("aside".into()).spawn(run);
}
