//! Pure cognition core for Eva: the decision v2 contract, the commit check
//! that turns a model proposal into allowed local effects, a small world model
//! of verifiable facts, semantic behaviour compilation, event wake filtering,
//! the money budget ledger and the operation lifecycle.
//!
//! No network, disk, audio, GUI or shell I/O lives here. The model chooses
//! intent; identity, time, facts, permissions and budget stay local.
pub mod behavior;
pub mod budget;
pub mod decision;
pub mod goals;
pub mod operation;
pub mod tools;
pub mod trigger;
pub mod validate;
pub mod world;
