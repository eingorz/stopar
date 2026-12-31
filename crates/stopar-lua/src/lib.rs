//! Lua scripts from tables run in a process of their own, `stopar-lua`, which has no access to files, the network,
//! other programs, or the game. This library has what Stopar and that process share: the [`protocol`] and what is
//! known about [`names`] and the [`source`] of scripts.

pub mod client;
pub mod keys;
pub mod names;
pub mod protocol;
pub mod source;
