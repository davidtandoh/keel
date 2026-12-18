extern crate self as keel;

pub mod benchmark;
pub mod discover;
pub mod dispatch;
pub mod experiment;
pub mod input;
pub mod job_wait;
pub mod local_file;
pub mod managed_fs;
pub mod pipeline;
pub mod proposals;
pub mod reaper;
pub mod schema;
pub mod session_backend;
pub mod setup_hub;
pub mod slo;
pub mod ssh;
pub mod takeover;
pub mod terminal_ws;
pub mod trace_backends;
pub mod workers;

use anyhow::Result;
use serde::Serialize;
use std::io::Write;

pub fn json(out: &mut impl Write, value: &impl Serialize) -> Result<()> {
    // Convert through Value to give every object key a stable lexical order.
    json_value(out, &serde_json::to_value(value)?)
}

/// Values already store object keys in lexical order.
pub fn json_value(out: &mut impl Write, value: &serde_json::Value) -> Result<()> {
    serde_json::to_writer_pretty(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}
