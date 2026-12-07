//! Notification delivery through yooooo-message-hub.
//!
//! Records live in `planning-core`; this module owns credential loading,
//! payload encoding, and background delivery.

pub use planning_core::notification::{
    JOB_DELIVERED, JOB_FAILED, JOB_NEEDS_REVIEW, JOB_PENDING, JOB_SENDING, JOB_WAITING,
    NotificationConfig, NotificationJob,
};

use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone, Debug, PartialEq)]
pub struct NotificationOutcome {
    pub status: String,
    pub sent_chunks: u32,
    pub error: String,
}

pub enum NotificationEvent {
    Complete(NotificationOutcome),
}

impl NotificationOutcome {
    pub fn delivered() -> Self {
        Self {
            status: JOB_DELIVERED.into(),
            sent_chunks: 0,
            error: String::new(),
        }
    }

    pub fn failed(error: impl Into<String>, sent_chunks: u32) -> Self {
        Self {
            status: JOB_FAILED.into(),
            sent_chunks,
            error: error.into(),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ClientFileConfig {
    pub endpoint: Option<String>,
    pub client_id: Option<String>,
    pub hmac_key: Option<String>,
    pub default_destination: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ClientCredentials {
    pub endpoint: String,
    pub client_id: String,
    pub hmac_key: String,
    pub default_destination: String,
}

pub fn notification_config_path() -> PathBuf {
    std::env::var_os("YOOOOO_NOTIFY_CONFIG")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".config/yooooo-notifier/client.json"))
        })
        .unwrap_or_else(|| PathBuf::from(".config/yooooo-notifier/client.json"))
}

pub fn load_credentials() -> Result<ClientCredentials, String> {
    let file = fs::read_to_string(notification_config_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<ClientFileConfig>(&raw).ok());
    let file_value = |name: &str| -> Option<String> {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                file.as_ref().and_then(|config| match name {
                    "YOOOOO_NOTIFY_URL" => config.endpoint.clone(),
                    "YOOOOO_NOTIFY_CLIENT_ID" => config.client_id.clone(),
                    "YOOOOO_NOTIFY_HMAC_KEY" => config.hmac_key.clone(),
                    _ => None,
                })
            })
    };
    let endpoint = file_value("YOOOOO_NOTIFY_URL")
        .unwrap_or_default()
        .trim()
        .trim_end_matches('/')
        .to_string();
    if !endpoint.starts_with("https://") || endpoint.len() <= "https://".len() {
        return Err("Notification endpoint is missing. Set YOOOOO_NOTIFY_URL or configure the shared client file.".into());
    }
    let hmac_key = file_value("YOOOOO_NOTIFY_HMAC_KEY").unwrap_or_default();
    if hmac_key.len() < 32 {
        return Err("Notification HMAC key is missing or too short. Set YOOOOO_NOTIFY_HMAC_KEY or configure the shared client file.".into());
    }
    let client_id = file_value("YOOOOO_NOTIFY_CLIENT_ID").unwrap_or_else(|| "planning-app".into());
    let default_destination = std::env::var("YOOOOO_NOTIFY_DESTINATION")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            file.as_ref()
                .and_then(|config| config.default_destination.clone())
        })
        .unwrap_or_default();
    if default_destination.trim().is_empty() {
        return Err("Notification destination is missing. Set it in Settings or configure the shared client file.".into());
    }
    Ok(ClientCredentials {
        endpoint,
        client_id,
        hmac_key,
        default_destination,
    })
}

pub fn signature(key: &str, client: &str, timestamp: i64, nonce: &str, body: &[u8]) -> String {
    let digest = sha2::Sha256::digest(body);
    let body_hash = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let canonical = format!("v1\n{client}\n{timestamp}\n{nonce}\n{body_hash}");
    let mut mac = HmacSha256::new_from_slice(key.as_bytes()).expect("HMAC accepts any key length");
    mac.update(canonical.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn random_nonce() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|_| "Could not generate a secure notification nonce.".to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn config_quote(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

pub struct PrivateTempFile(PathBuf);

impl Drop for PrivateTempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn write_private_temp(name: &str, bytes: &[u8]) -> Result<PrivateTempFile, String> {
    let unique = planning_core::opencode::new_session_id();
    let path = std::env::temp_dir().join(format!(
        "planning-notify-{}-{unique}-{name}",
        std::process::id()
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|error| format!("Could not create a private notification file: {error}"))?;
    let guard = PrivateTempFile(path);
    let write_result = file.write_all(bytes).and_then(|()| file.flush());
    drop(file);
    write_result.map_err(|error| format!("Could not write a notification file: {error}"))?;
    Ok(guard)
}

pub fn send(
    job: &NotificationJob,
    config: &NotificationConfig,
) -> Result<NotificationOutcome, String> {
    let credentials = load_credentials()?;
    let destination = if config.destination.trim().is_empty() {
        credentials.default_destination.clone()
    } else {
        config.destination.trim().to_string()
    };
    let body = notification_payload(job, &destination)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "System clock is before the Unix epoch.".to_string())?
        .as_secs() as i64;
    let nonce = random_nonce()?;
    let signed = signature(
        &credentials.hmac_key,
        &credentials.client_id,
        timestamp,
        &nonce,
        &body,
    );
    let body_file = write_private_temp("body.json", &body)?;
    let curl_config = format!(
        "url = \"{}\"\nrequest = \"POST\"\nsilent\nshow-error\nlocation\nmax-time = 50\nproto = \"=https\"\nproto-redir = \"=https\"\nwrite-out = \"\\n%{{http_code}}\"\nheader = \"Content-Type: application/json; charset=utf-8\"\nheader = \"User-Agent: planning-notifier/1.0.0\"\nheader = \"X-Notify-Client: {}\"\nheader = \"X-Notify-Timestamp: {}\"\nheader = \"X-Notify-Nonce: {}\"\nheader = \"X-Notify-Signature: v1={}\"\ndata-binary = \"@{}\"\n",
        config_quote(&credentials.endpoint),
        config_quote(&credentials.client_id),
        timestamp,
        nonce,
        signed,
        config_quote(&body_file.0.to_string_lossy()),
    );
    let config_file = write_private_temp("curl.config", curl_config.as_bytes())?;
    let output = Command::new("curl")
        .arg("--config")
        .arg(&config_file.0)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("Could not start the notification client: {error}"))?;
    drop(config_file);
    drop(body_file);
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let (raw_body, status_text) = text.rsplit_once('\n').unwrap_or((&text, "0"));
    let status = status_text.trim().parse::<u16>().unwrap_or(0);
    let parsed: serde_json::Value =
        serde_json::from_str(raw_body.trim()).unwrap_or(serde_json::Value::Null);
    let ok = parsed
        .get("ok")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let delivered = parsed.get("status").and_then(serde_json::Value::as_str) == Some("delivered");
    let sent_chunks = parsed
        .get("sent_chunks")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u32;
    if (200..300).contains(&status) && ok && delivered {
        return Ok(NotificationOutcome::delivered());
    }
    let reason = parsed
        .get("error")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown_error");
    let description = parsed
        .get("description")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let detail = if description.is_empty() {
        reason.to_string()
    } else {
        format!("{reason}: {description}")
    };
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let suffix = if stderr.is_empty() {
        String::new()
    } else {
        format!(" ({stderr})")
    };
    Ok(NotificationOutcome::failed(
        format!("Notification service returned HTTP {status}: {detail}{suffix}"),
        sent_chunks,
    ))
}

pub fn publication_summary(markdown: &str) -> String {
    let mut lines = Vec::new();
    let mut chars = 0usize;
    for line in markdown.lines() {
        let text = line.trim();
        if text.is_empty() || text.starts_with('#') || text.starts_with("<!--") {
            continue;
        }
        lines.push(text.to_string());
        chars += text.chars().count();
        if chars >= 900 {
            break;
        }
    }
    let mut summary = lines.join("\n");
    if summary.chars().count() > 1100 {
        summary = summary.chars().take(1097).collect::<String>() + "...";
    }
    summary
}

pub fn table_cells(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !(trimmed.starts_with('|') && trimmed.ends_with('|')) {
        return None;
    }
    Some(
        trimmed[1..trimmed.len() - 1]
            .split('|')
            .map(|cell| cell.trim().replace("\\|", "|"))
            .collect(),
    )
}

pub fn is_table_separator(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let value = cell.trim().trim_matches(':').trim();
            !value.is_empty() && value.chars().all(|character| character == '-')
        })
}

/// Telegram Rich Markdown renders links but not pipe tables. Convert report
/// tables to compact bullet lines before sending, leaving all other Markdown
/// text unchanged.
pub fn telegram_message_body(summary: &str, url: &str) -> String {
    let lines: Vec<&str> = summary.lines().collect();
    let mut output = String::new();
    let mut index = 0usize;
    while index < lines.len() {
        if table_cells(lines[index]).is_some() {
            let mut rows = Vec::new();
            while index < lines.len() {
                let Some(cells) = table_cells(lines[index]) else {
                    break;
                };
                rows.push(cells);
                index += 1;
            }
            let headers = rows.first().cloned().unwrap_or_default();
            for cells in rows.iter().skip(1) {
                if is_table_separator(cells) {
                    continue;
                }
                let mut parts = Vec::new();
                for (position, cell) in cells.iter().enumerate() {
                    let value = cell.trim();
                    if value.is_empty() || value == "—" {
                        continue;
                    }
                    if position == 0 {
                        parts.push(value.to_string());
                    } else if let Some(header) = headers.get(position) {
                        if header.trim().is_empty() {
                            parts.push(value.to_string());
                        } else {
                            parts.push(format!("{} {}", header.trim(), value));
                        }
                    } else {
                        parts.push(value.to_string());
                    }
                }
                if !parts.is_empty() {
                    output.push_str("- ");
                    output.push_str(&parts.join("；"));
                    output.push('\n');
                }
            }
            if !rows.is_empty() {
                output.push('\n');
            }
            continue;
        }
        let line = lines[index].trim_end();
        if !line.trim().is_empty() {
            output.push_str(line);
            output.push_str("\n\n");
        }
        index += 1;
    }
    let body = output.trim().to_string();
    if url.trim().is_empty() {
        body
    } else {
        format!("{body}\n\nOnline report: {}", url.trim())
    }
}

pub fn notification_payload(job: &NotificationJob, destination: &str) -> Result<Vec<u8>, String> {
    let body = telegram_message_body(&job.summary, &job.url);
    let title = format!("✅ **{}**", job.title.trim());
    serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "id": job.id,
        "provider": "client_payload",
        "destination": destination,
        "params": { "title": title, "body": body }
    }))
    .map_err(|error| format!("Could not encode notification: {error}"))
}

pub fn direct_fingerprint(occurrence: u64, final_run: u64, summary: &str) -> String {
    let input = format!("{occurrence}:{final_run}:{summary}");
    format!("{:x}", Sha256::digest(input.as_bytes()))
}
