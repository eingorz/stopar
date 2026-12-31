//! Runs a session on a thread of its own, so that the window never waits for it.

use crate::{Command, Config, Error, Origin, Reply, Session};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::mpsc::{Sender, channel},
    thread,
};
use stopar_target::Memory;

type Answer = Box<dyn FnOnce(Result<Reply, Error>) + Send>;
type Opened = Result<(Memory, stopar_helper::Client), Error>;

enum Message {
    Run(Origin, Command, Answer),
    /// The helper has started, or the user has closed the password prompt.
    Attach(Opened, Answer),
}

/// Dropping it ends the session, which releases frozen values.
pub struct Worker {
    queue: Sender<Message>,
    helper: PathBuf,
}

impl Worker {
    pub fn start(config: Config) -> Self {
        let helper = config.helper.clone();
        let (queue, messages) = channel();
        thread::Builder::new()
            .name("session".into())
            .spawn(move || {
                let mut session = Session::new(config);
                for message in messages {
                    // A bug in one command must not take the table with unsaved changes along.
                    let guarded = |run: &mut dyn FnMut() -> Result<Reply, Error>| {
                        catch_unwind(AssertUnwindSafe(run)).unwrap_or(Err(Error::Internal))
                    };
                    match message {
                        Message::Run(origin, command, answer) => {
                            answer(guarded(&mut || session.execute(origin, command.clone())));
                        }
                        Message::Attach(opened, answer) => {
                            let mut opened = Some(opened);
                            answer(guarded(&mut || session.attach_opened(opened.take().ok_or(Error::Internal)??)));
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
        let aside = |run: Box<dyn FnOnce() + Send>| {
            let _ = thread::Builder::new().name("aside".into()).spawn(run);
        };
        match command {
            Command::DescribeProcesses => {
                aside(Box::new(move || answer(Ok(Reply::Descriptions(crate::describe_processes())))))
            }
            Command::FindProgram { program, file } => aside(Box::new(move || {
                answer(Ok(Reply::Descriptions(crate::pointers::find_program(&program, &file))));
            })),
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
