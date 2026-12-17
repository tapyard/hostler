//! Machines (P7): the person's other computers, read and powered over ssh. The configuration
//! is `machines.toml` in hostler's home; the service owns the reads (`service`), the CLI
//! `hostler machines` and the app show them.

pub mod config;
pub mod edit;
pub mod power;
pub mod probe;
pub mod run;
pub mod service;
