// Compile the actual Portico gate, including its private transport handoff,
// without merging the isolated proof's dependency graph with the main workspace.
#[path = "../../../crates/portico-rdp/src/lib.rs"]
pub mod gate;
mod probe;

pub use probe::{Error, run};
