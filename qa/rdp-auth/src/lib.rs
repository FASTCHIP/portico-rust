// Compile the actual PTSR gate, including its private transport handoff,
// without merging the isolated proof's dependency graph with the main workspace.
#[path = "../../../crates/ptsr-rdp/src/lib.rs"]
pub mod gate;
mod probe;

pub use probe::{Error, run};
