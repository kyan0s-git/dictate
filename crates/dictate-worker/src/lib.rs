//! The worker process (SPEC §3.1): runs heavy, crash-prone inference out of
//! the main process. Every stage checkpoints to the store so a crash or kill
//! resumes from the last completed step.

pub mod energy;
pub mod engines;
pub mod models;
pub mod overlap;
pub mod paths;
pub mod pipeline;
pub mod protocol;
pub mod roles;
pub mod supervisor;
