extern crate self as keel;

pub mod benchmark;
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
pub mod slo;
pub mod takeover;
pub mod terminal_ws;
pub mod workers;

use anyhow::Result;
use serde::Serialize;
use std::io::Write;

pub fn json(out: &mut impl Write, value: &impl Serialize) -> Result<()> {
    // Convert through Value to give every object key a stable lexical order.
    serde_json::to_writer_pretty(&mut *out, &serde_json::to_value(value)?)?;
    writeln!(out)?;
    Ok(())
}
