//! What AI agents may ask for. `stopar-mcp` turns calls of an agent into a [`Tool`] and sends it over a unix socket to
//! the window of Stopar, which decides about it and does it. Neither side trusts what the other one sends.
//!
//! There is no message with which an agent could turn the access on, choose a game or answer a question for the user.

mod socket;
mod tools;

pub use socket::{Listener, Peer, connect, runtime_dir};
pub use tools::*;

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// Changes when an older program on the other side would not understand the messages.
pub const VERSION: u32 = 2;
/// More than the longest script and the longest answer take.
pub const MAX_MESSAGE: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ToWindow {
    /// The first message. The name is what the agent calls itself, so it is only shown.
    Hello {
        version: u32,
        name: String,
    },
    Call {
        id: u32,
        tool: Tool,
    },
    /// Nobody waits for the answer any more. A scan that the call has started ends, a question is withdrawn.
    Cancel {
        id: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum FromWindow {
    Welcome,
    /// The connection ends with this.
    Refused {
        why: String,
    },
    Progress {
        id: u32,
        share: Option<f32>,
        text: String,
    },
    Answer {
        id: u32,
        result: Result<serde_json::Value, String>,
    },
}

fn bad(text: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

/// The length as four bytes and then JSON.
pub fn send(to: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let mut frame = vec![0; 4];
    serde_json::to_writer(&mut frame, message)?;
    let len = frame.len() - 4;
    if len > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the message is too long"));
    }
    frame[..4].copy_from_slice(&(len as u32).to_le_bytes());
    to.write_all(&frame)
}

/// The next message. An error of the kind `InvalidData` means that the other side does not follow the protocol.
pub fn receive<T: for<'de> Deserialize<'de>>(from: &mut impl Read) -> io::Result<T> {
    let mut len = [0; 4];
    from.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(bad("a message is too long"));
    }
    // What was announced takes memory only once it comes.
    let mut body = Vec::new();
    if from.take(len as u64).read_to_end(&mut body)? != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    serde_json::from_slice(&body).map_err(|_| bad("a message makes no sense"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_and_their_length_has_a_limit() {
        let tool = Tool::FirstScan(FirstScan {
            value_type: ScanType::Float,
            compare: FirstCompare::Between,
            value: Some("1".into()),
            value2: Some("2".into()),
            writable_only: true,
            aligned: true,
        });
        let message = ToWindow::Call { id: 7, tool };
        let mut wire = Vec::new();
        send(&mut wire, &message).unwrap();
        assert_eq!(receive::<ToWindow>(&mut wire.as_slice()).unwrap(), message);

        let e = receive::<ToWindow>(&mut u32::MAX.to_le_bytes().as_slice()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        let e = receive::<ToWindow>(&mut (MAX_MESSAGE as u32).to_le_bytes().as_slice()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
        assert!(send(&mut Vec::new(), &"x".repeat(MAX_MESSAGE)).is_err());
        let deep = "[".repeat(100_000);
        let mut wire = (deep.len() as u32).to_le_bytes().to_vec();
        wire.extend(deep.bytes());
        assert!(receive::<ToWindow>(&mut wire.as_slice()).is_err());
    }

    #[test]
    fn damaged_messages_are_errors_and_never_a_panic() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let args = serde_json::json!({"entry": 3, "value": 5});
        let mut wire = Vec::new();
        send(&mut wire, &ToWindow::Call { id: 1, tool: Tool::parse("set_value", args).unwrap() }).unwrap();
        for _ in 0..50_000 {
            let mut damaged = wire.clone();
            for _ in 0..1 + next() % 3 {
                let at = 4 + next() as usize % (damaged.len() - 4);
                match next() % 3 {
                    0 => damaged[at] = next() as u8,
                    1 => drop(damaged.remove(at)),
                    _ => damaged.insert(at, next() as u8),
                }
            }
            let len = damaged.len() as u32 - 4;
            damaged[..4].copy_from_slice(&len.to_le_bytes());
            let _ = receive::<ToWindow>(&mut damaged.as_slice());
        }
    }
}
