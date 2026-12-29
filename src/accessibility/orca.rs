//! Orca screen reader management
//!
//! Handles starting Orca via systemd user service or directly.

use anyhow::{Context, Result};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::sleep;
use tracing::{debug, info, warn};

use super::systemd;
use crate::config::AccessibilityConfig;

/// Global flag to track if Orca was started by us
static ORCA_STARTED: AtomicBool = AtomicBool::new(false);

/// Global handle to Orca process if started directly
static ORCA_PROCESS: Mutex<Option<Child>> = Mutex::const_new(None);

/// Start Orca screen reader
pub async fn start_orca(config: &AccessibilityConfig) -> Result<()> {
    // Reap our previous child first if it died: a lingering zombie
    // would make the pgrep check below (and Orca's own --replace
    // handshake) believe an Orca is still running.
    reap_exited_orca().await;

    // Check if Orca is already running
    if is_orca_running().await {
        info!("Orca is already running");
        return Ok(());
    }

    // Ensure AT-SPI bus is available
    ensure_atspi_bus().await?;

    // Always start Orca directly (not via systemd) so it inherits
    // waygreet's environment variables (WAYLAND_DISPLAY, AT-SPI bus, etc.)
    // The systemd orca.service doesn't have these set correctly.
    start_orca_directly(config).await?;
    ORCA_STARTED.store(true, Ordering::SeqCst);

    Ok(())
}

/// Start Orca via systemd user service
#[allow(dead_code)]
async fn start_orca_via_systemd() -> Result<()> {
    info!("Attempting to start Orca via systemd");

    // Check if orca.service is available
    if !systemd::is_service_available("orca.service").await {
        anyhow::bail!("orca.service not found");
    }

    // Start the service
    systemd::start_service("orca.service").await?;

    // Wait for Orca to initialize
    sleep(Duration::from_millis(1000)).await;

    // Verify it's running
    if systemd::is_service_active("orca.service").await {
        info!("Orca started via systemd");
        Ok(())
    } else {
        anyhow::bail!("Orca service did not start properly")
    }
}

/// Start Orca directly as a subprocess
async fn start_orca_directly(config: &AccessibilityConfig) -> Result<()> {
    info!("Starting Orca directly as subprocess");

    let mut cmd = Command::new(&config.orca_path);
    cmd.args(&config.orca_args);

    // Set up environment - ensure accessibility is enabled
    cmd.env("GTK_MODULES", "gail:atk-bridge");
    cmd.env("GNOME_ACCESSIBILITY", "1");

    // Log the key environment variables for debugging
    if let Ok(wayland_display) = std::env::var("WAYLAND_DISPLAY") {
        info!("WAYLAND_DISPLAY={}", wayland_display);
    } else {
        warn!("WAYLAND_DISPLAY not set!");
    }

    // Redirect stdout to null, but capture stderr for debugging
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::piped());

    let mut child = cmd.spawn()
        .with_context(|| format!("Failed to spawn {}", config.orca_path))?;

    info!("Orca started with PID {}", child.id().unwrap_or(0));

    // Spawn a task to log stderr output
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(async move {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                debug!("Orca stderr: {}", line);
            }
        });
    }

    // Store the process handle
    let orca_pid = child.id().unwrap_or(0);
    let mut guard = ORCA_PROCESS.lock().await;
    *guard = Some(child);
    drop(guard);

    // Reap the child when it exits. Nothing else wait()s on it, so
    // without this a dead Orca stays a zombie for the rest of the
    // greeter session — and a zombie still matches the pgrep in
    // is_orca_running() and in Orca's own --replace handshake, so
    // every later restart would be suppressed or hang forever.
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_millis(500)).await;
            if reap_exited_orca().await {
                break; // Our child exited and was reaped
            }
            let guard = ORCA_PROCESS.lock().await;
            match guard.as_ref() {
                Some(child) if child.id() == Some(orca_pid) => {}
                // Stopped or replaced: that path owns the handle now
                _ => break,
            }
        }
    });

    // Wait for Orca to initialize
    sleep(Duration::from_millis(1500)).await;

    // Reap first so the check below cannot mistake a zombie for a
    // running Orca
    reap_exited_orca().await;

    // Check if it's still running
    if is_orca_running().await {
        info!("Orca is running");
        Ok(())
    } else {
        warn!("Orca may have exited early - check logs for stderr output");
        Ok(()) // Don't fail - it might start up slower
    }
}

/// Reap the stored Orca child if it has already exited.
///
/// A child that nobody wait()s on stays a zombie (`<defunct>`)
/// until its parent exits. A zombie Orca is worse than a dead one:
/// `pgrep -x orca` still matches it, so `is_orca_running()` reports
/// a corpse as running, and a newly spawned `orca --replace` hangs
/// forever in its cleanup loop trying to replace it. Returns true
/// if a dead child was found and reaped.
async fn reap_exited_orca() -> bool {
    let mut guard = ORCA_PROCESS.lock().await;
    if let Some(child) = guard.as_mut() {
        match child.try_wait() {
            Ok(Some(status)) => {
                warn!("Orca exited: {}", status);
                *guard = None;
                ORCA_STARTED.store(false, Ordering::SeqCst);
                return true;
            }
            Ok(None) => {}
            Err(e) => warn!("Failed to check Orca child state: {}", e),
        }
    }
    false
}

/// Check if Orca is currently running under our own UID.
///
/// Scoped to the greeter's user (see `super::own_process_running`):
/// another user's Orca must not suppress this session's screen reader.
pub async fn is_orca_running() -> bool {
    super::own_process_running("orca").await
}

/// Ensure the AT-SPI D-Bus bus is available
async fn ensure_atspi_bus() -> Result<()> {
    // Check if at-spi-bus-launcher is available via systemd
    if systemd::is_user_session_available().await
        && systemd::is_service_available("at-spi-dbus-bus.service").await
        && !systemd::is_service_active("at-spi-dbus-bus.service").await
    {
        debug!("Starting at-spi-dbus-bus.service");
        if let Err(e) = systemd::start_service("at-spi-dbus-bus.service").await {
            warn!("Failed to start AT-SPI bus service: {}", e);
        }
    }

    // Also try to start the launcher directly if needed
    let output = Command::new("at-spi-bus-launcher")
        .args(["--launch-immediately"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    match output {
        Ok(mut child) => {
            // Let it run in the background
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            debug!("Started at-spi-bus-launcher");
        }
        Err(e) => {
            debug!("Could not start at-spi-bus-launcher: {}", e);
            // This is okay - it might already be running or started by systemd
        }
    }

    // Wait a moment for the bus to be ready
    sleep(Duration::from_millis(200)).await;

    Ok(())
}

/// Stop Orca screen reader
#[allow(dead_code)]
pub async fn stop_orca() -> Result<()> {
    if !ORCA_STARTED.load(Ordering::SeqCst) {
        return Ok(());
    }

    info!("Stopping Orca");

    // If started via systemd, stop it that way
    if systemd::is_systemctl_available().await
        && systemd::is_service_active("orca.service").await
    {
        let _ = systemd::stop_service("orca.service").await;
    }

    // If we have a direct process handle, kill it
    let mut guard = ORCA_PROCESS.lock().await;
    if let Some(ref mut child) = *guard {
        let _ = child.kill().await;
        *guard = None;
    }

    ORCA_STARTED.store(false, Ordering::SeqCst);

    Ok(())
}

/// Restart Orca (useful if it crashes)
#[allow(dead_code)]
pub async fn restart_orca(config: &AccessibilityConfig) -> Result<()> {
    stop_orca().await?;
    sleep(Duration::from_millis(500)).await;
    start_orca(config).await
}
