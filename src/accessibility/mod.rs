//! Accessibility services management
//!
//! This module handles starting and managing accessibility services:
//! - Orca screen reader
//! - PipeWire audio
//! - systemd user service control

pub mod audio;
pub mod orca;
pub mod systemd;

use std::process::Stdio;
use tokio::process::Command;

/// This process's real UID, read from `/proc/self/status`.
///
/// Used to scope process-existence checks to our own user: a greeter
/// must not mistake another user's Orca/PipeWire/WirePlumber processes
/// for its own session's services.
pub(crate) fn own_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

/// Check whether a process with the exact name `name` is running under
/// OUR uid.
///
/// The previous implementation used bare `pgrep -x <name>`, which matches
/// processes of every user on the machine: another user's running Orca
/// suppressed the greeter's own Orca startup, and another user's audio
/// processes were treated as sufficient for the greeter's session. The
/// check is now restricted with `pgrep -u <uid>`.
pub(crate) async fn own_process_running(name: &str) -> bool {
    let mut cmd = Command::new("pgrep");
    cmd.args(["-x", name]);
    if let Some(uid) = own_uid() {
        cmd.args(["-u", &uid.to_string()]);
    }
    let output = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;

    output.map(|s| s.success()).unwrap_or(false)
}
