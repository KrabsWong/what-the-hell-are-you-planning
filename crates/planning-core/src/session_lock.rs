//! Exclusive per-session lease files shared by local execution and workspace setup.

/// Lock one agent session directory/session pair with a non-blocking `flock`.
///
/// The returned file owns the lock: dropping it releases the lease. A process
/// that already holds the session receives a user-facing error instead of
/// resuming the same session concurrently.
#[cfg(unix)]
pub fn lock(
    directory: &std::path::Path,
    session_id: Option<&str>,
    lease_dir: Option<&std::path::Path>,
) -> Result<Option<std::fs::File>, String> {
    use sha2::{Digest, Sha256};
    use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
    let Some(session) = session_id else {
        return Ok(None);
    };
    let mut hash = Sha256::new();
    hash.update(directory.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(session.as_bytes());
    let digest = format!("{:x}", hash.finalize());
    let path = if let Some(dir) = lease_dir {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("Cannot create session lease directory: {e}"))?;
        dir.join(format!("session-{digest}.lock"))
    } else {
        std::env::temp_dir().join(format!("task-manager-session-{digest}.lock"))
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("Cannot lock OpenCode session: {e}"))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("This OpenCode session is still running, possibly from an earlier app instance. Wait for it to finish before resuming.".into());
    }
    Ok(Some(file))
}

#[cfg(not(unix))]
pub fn lock(
    _directory: &std::path::Path,
    _session_id: Option<&str>,
    _lease_dir: Option<&std::path::Path>,
) -> Result<Option<std::fs::File>, String> {
    Ok(None)
}
