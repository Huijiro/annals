//! Core of annals: the Store trait and its backends, the Change Log, Documents,
//! the Index, and the operations layer shared by the MCP server and the CLI.

pub mod change;
pub mod credentials;
pub mod document;
pub mod index;
pub mod ops;
pub mod project;
pub mod reference;
pub mod revision;
pub mod secrets;
pub mod skill;
pub mod state;
pub mod store;
