//! Pure, process-free OpenCode helpers shared with the agent runtime.
//!
//! The desktop/server adapter that spawns `opencode` lives in `agent-runtime`;
//! only identifiers, timestamps, and model validation are needed by the domain.

/// Keep timestamps readable and preserve the originating UTC offset.
pub fn timestamp() -> String {
    chrono::Local::now()
        .format("%Y-%m-%d %H:%M:%S %:z")
        .to_string()
}

pub fn valid_model(model: &str) -> bool {
    let Some((provider, name)) = model.split_once('/') else {
        return false;
    };
    !provider.is_empty() && !name.is_empty() && !model.chars().any(char::is_whitespace)
}

/// Persist this ID before launch, so even an exit before the first event can be resumed.
pub fn new_session_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "ses_tm{:x}{:x}{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}
