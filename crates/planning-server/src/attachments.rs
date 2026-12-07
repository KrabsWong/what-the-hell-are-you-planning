//! Content-addressed server attachment storage under `<data_dir>/attachments/`.
//!
//! In `"sqlite"` mode this directory is authoritative. In `"cloudflare"` mode
//! Cloudflare R2 is authoritative and this directory is a bounded LRU cache.

use crate::{
    config::{ServerConfig, StorageBackend},
    error::ApiError,
    storage::run_blocking,
};
use planning_core::{attachments::Attachment, remote_api::RemoteApi};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

pub const MAX_BYTES: u64 = planning_core::attachments::MAX_BYTES;

/// Attachment transport selected by `storage_backend`.
pub enum AttachmentBackend {
    Sqlite {
        data_dir: PathBuf,
    },
    Cloudflare(CloudflareAttachments),
}

impl AttachmentBackend {
    pub fn from_config(config: &ServerConfig) -> Result<Self, String> {
        let data_dir = config.data_dir.clone();
        fs::create_dir_all(data_dir.join("attachments"))
            .map_err(|error| format!("Cannot create attachment folder: {error}"))?;
        match config.storage_backend {
            StorageBackend::Sqlite => Ok(Self::Sqlite { data_dir }),
            StorageBackend::Cloudflare => {
                let token = config.cloudflare.auth_token()?;
                let base_url = config.cloudflare.api_base_url.clone();
                let api = run_blocking(move || RemoteApi::new(&base_url, &token))?;
                let root = data_dir.join("attachments");
                Ok(Self::Cloudflare(CloudflareAttachments {
                    api,
                    data_dir,
                    root,
                    max_bytes: config.attachment_cache_max_bytes,
                    gate: Mutex::new(()),
                }))
            }
        }
    }

    pub fn exists(&self, sha: &str) -> Result<bool, ApiError> {
        match self {
            Self::Sqlite { data_dir } => exists(data_dir, sha),
            Self::Cloudflare(cloudflare) => cloudflare.exists(sha),
        }
    }

    pub fn read(&self, sha: &str) -> Result<Vec<u8>, ApiError> {
        match self {
            Self::Sqlite { data_dir } => read(data_dir, sha),
            Self::Cloudflare(cloudflare) => cloudflare.read(sha),
        }
    }

    pub fn write(
        &self,
        sha: &str,
        bytes: &[u8],
        media_type: &str,
        extension: &str,
    ) -> Result<(), ApiError> {
        match self {
            Self::Sqlite { data_dir } => write(data_dir, sha, bytes),
            Self::Cloudflare(cloudflare) => cloudflare.write(sha, bytes, media_type, extension),
        }
    }

    /// Resolve one Research material to a local regular file, downloading from
    /// Cloudflare R2 (and caching it) when necessary.
    pub fn resolve(&self, attachment: &Attachment) -> Result<PathBuf, String> {
        match self {
            Self::Sqlite { data_dir } => planning_core::attachments::resolve(data_dir, attachment),
            Self::Cloudflare(cloudflare) => cloudflare.resolve(attachment),
        }
    }

    /// Fetch a lazily persisted run body from Cloudflare D1 without holding the
    /// engine mutex. `None` means the selected backend is local-only.
    pub fn remote_run_body(&self, run_id: u64) -> Option<Result<Option<String>, String>> {
        match self {
            Self::Sqlite { .. } => None,
            Self::Cloudflare(cloudflare) => Some(cloudflare.run_body(run_id)),
        }
    }
}

pub struct CloudflareAttachments {
    api: RemoteApi,
    data_dir: PathBuf,
    root: PathBuf,
    max_bytes: Option<u64>,
    /// Serializes cache inserts/evictions without holding the lock across a
    /// remote request. Remote reads happen outside this gate.
    gate: Mutex<()>,
}

impl CloudflareAttachments {
    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn exists(&self, sha: &str) -> Result<bool, ApiError> {
        validate(sha)?;
        let api = &self.api;
        run_blocking(move || api.attachment_head(sha))
            .map_err(|error| {
                ApiError::internal(format!("Cannot probe Cloudflare attachment: {error}"))
            })
    }

    fn read(&self, sha: &str) -> Result<Vec<u8>, ApiError> {
        validate(sha)?;
        let cached = self.root.join(sha);
        if let Some(bytes) = read_cache_file(&cached, sha) {
            touch(&cached);
            return Ok(bytes);
        }
        let bytes = self.fetch_remote(sha)?;
        if let Err(error) = self.store_cache_file(sha, &bytes) {
            tracing::warn!(sha, error = %error.error, "cannot cache Cloudflare attachment");
        }
        Ok(bytes)
    }

    fn write(
        &self,
        sha: &str,
        bytes: &[u8],
        media_type: &str,
        extension: &str,
    ) -> Result<(), ApiError> {
        validate(sha)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(ApiError::invalid("Attachments must be 25 MiB or smaller."));
        }
        let actual = digest(bytes);
        if actual != sha {
            return Err(ApiError::invalid(format!(
                "Uploaded content hashed to {actual}, not {sha}."
            )));
        }
        let api = &self.api;
        run_blocking(move || api.attachment_put(sha, bytes, media_type, extension))
            .map_err(|error| {
                ApiError::internal(format!("Cannot upload Cloudflare attachment: {error}"))
            })?;
        if let Err(error) = self.store_cache_file(sha, bytes) {
            tracing::warn!(sha, error = %error.error, "cannot cache Cloudflare attachment");
        }
        Ok(())
    }

    fn resolve(&self, attachment: &Attachment) -> Result<PathBuf, String> {
        if attachment.content_sha256.len() != 64 {
            return Err("Attachment has no content hash to download.".into());
        }
        let relative = Path::new(&attachment.relative_path);
        let Some(name) = relative.file_name().and_then(|name| name.to_str()) else {
            return Err("Invalid managed attachment path.".into());
        };
        let destination = self.root.join(name);
        if destination.is_file() {
            touch(&destination);
            return planning_core::attachments::resolve_local(&self.data_dir, attachment);
        }
        let cached = self.root.join(&attachment.content_sha256);
        let bytes = match read_cache_file(&cached, &attachment.content_sha256) {
            Some(bytes) => {
                touch(&cached);
                bytes
            }
            None => self
                .fetch_remote(&attachment.content_sha256)
                .map_err(|error| error.error)?,
        };
        {
            let _guard = self.lock();
            write_cache_file(&destination, &bytes)
                .map_err(|error| format!("Cannot install attachment cache: {}", error.error))?;
            self.enforce_cap_locked()
                .map_err(|error| format!("Cannot enforce attachment cache cap: {}", error.error))?;
        }
        planning_core::attachments::resolve_local(&self.data_dir, attachment)
    }

    fn run_body(&self, run_id: u64) -> Result<Option<String>, String> {
        let api = &self.api;
        match run_blocking(move || api.run_body(run_id)) {
            Ok(value) => Ok(value
                .get("body")
                .and_then(serde_json::Value::as_str)
                .or_else(|| value.get("output").and_then(serde_json::Value::as_str))
                .map(str::to_owned)),
            Err(error) if error.status == Some(404) => Ok(None),
            Err(error) => Err(format!("Cannot read Cloudflare run body: {error}")),
        }
    }

    fn fetch_remote(&self, sha: &str) -> Result<Vec<u8>, ApiError> {
        let api = &self.api;
        let bytes = run_blocking(move || api.attachment_get(sha))
            .map_err(|error| ApiError::internal(format!("Cannot download attachment: {error}")))?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(ApiError::conflict("Attachment exceeds the size limit."));
        }
        if digest(&bytes) != sha {
            return Err(ApiError::conflict(
                "Downloaded attachment content does not match its SHA-256 name.",
            ));
        }
        Ok(bytes)
    }

    fn store_cache_file(&self, sha: &str, bytes: &[u8]) -> Result<(), ApiError> {
        let _guard = self.lock();
        write_cache_file(&self.root.join(sha), bytes)?;
        self.enforce_cap_locked()
    }

    /// Evict the oldest cached files (by modification time) until the cache is
    /// back under `attachment_cache_max_bytes`. Must be called with the gate
    /// held.
    fn enforce_cap_locked(&self) -> Result<(), ApiError> {
        let Some(max_bytes) = self.max_bytes else {
            return Ok(());
        };
        let mut entries = Vec::new();
        let mut total = 0u64;
        let reader = match fs::read_dir(&self.root) {
            Ok(reader) => reader,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(ApiError::internal(format!(
                    "Cannot inspect attachment cache: {error}"
                )));
            }
        };
        for entry in reader {
            let entry = entry.map_err(|error| {
                ApiError::internal(format!("Cannot inspect attachment cache entry: {error}"))
            })?;
            let metadata = match entry.metadata() {
                Ok(metadata) if metadata.is_file() => metadata,
                _ => continue,
            };
            total = total.saturating_add(metadata.len());
            entries.push((
                entry.path(),
                metadata.len(),
                metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            ));
        }
        if total <= max_bytes {
            return Ok(());
        }
        entries.sort_by_key(|(_, _, modified)| *modified);
        for (path, len, _) in entries {
            if total <= max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
        Ok(())
    }
}

fn read_cache_file(path: &Path, sha: &str) -> Option<Vec<u8>> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAX_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    (digest(&bytes) == sha).then_some(bytes)
}

fn write_cache_file(path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
    let Some(parent) = path.parent() else {
        return Err(ApiError::internal("Attachment cache path has no parent."));
    };
    fs::create_dir_all(parent)
        .map_err(|error| ApiError::internal(format!("Cannot create attachment cache: {error}")))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("attachment");
    let temporary = parent.join(format!(".cache-{}-{name}", std::process::id()));
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary).map_err(|error| {
            ApiError::internal(format!("Cannot create attachment cache file: {error}"))
        })?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| {
                ApiError::internal(format!("Cannot write attachment cache file: {error}"))
            })?;
    }
    fs::rename(&temporary, path).map_err(|error| {
        ApiError::internal(format!("Cannot install attachment cache file: {error}"))
    })
}

fn touch(path: &Path) {
    if let Ok(file) = fs::File::open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

/// Infer the Worker's `X-Attachment-Ext` and media type from container magic.
pub fn sniff_media_type(bytes: &[u8]) -> (&'static str, &'static str) {
    if bytes.starts_with(b"%PDF-") {
        ("application/pdf", "pdf")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        ("image/png", "png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        ("image/jpeg", "jpg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        ("image/webp", "webp")
    } else {
        ("application/octet-stream", "bin")
    }
}

pub fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn path_for(data_dir: &Path, sha: &str) -> PathBuf {
    data_dir.join("attachments").join(sha)
}

pub fn exists(data_dir: &Path, sha: &str) -> Result<bool, ApiError> {
    validate(sha)?;
    let path = path_for(data_dir, sha);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(ApiError::conflict("Attachment path is not a regular file."));
            }
            verify(&path, sha)?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ApiError::internal(format!(
            "Cannot inspect attachment: {error}"
        ))),
    }
}

pub fn read(data_dir: &Path, sha: &str) -> Result<Vec<u8>, ApiError> {
    validate(sha)?;
    let path = path_for(data_dir, sha);
    if !path.is_file() {
        return Err(ApiError::not_found("Attachment not found."));
    }
    let bytes = fs::read(&path)
        .map_err(|error| ApiError::internal(format!("Cannot read attachment: {error}")))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ApiError::conflict("Attachment exceeds the size limit."));
    }
    let actual = digest(&bytes);
    if actual != sha {
        return Err(ApiError::conflict(
            "Attachment content does not match its SHA-256 name.",
        ));
    }
    Ok(bytes)
}

pub fn write(data_dir: &Path, sha: &str, bytes: &[u8]) -> Result<(), ApiError> {
    validate(sha)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ApiError::invalid("Attachments must be 25 MiB or smaller."));
    }
    let actual = digest(bytes);
    if actual != sha {
        return Err(ApiError::invalid(format!(
            "Uploaded content hashed to {actual}, not {sha}."
        )));
    }
    let directory = data_dir.join("attachments");
    fs::create_dir_all(&directory)
        .map_err(|error| ApiError::internal(format!("Cannot create attachment folder: {error}")))?;
    let path = path_for(data_dir, sha);
    if path.is_file() {
        verify(&path, sha)?;
        return Ok(());
    }
    let temporary = directory.join(format!(".upload-{}-{}", std::process::id(), sha));
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| ApiError::internal(format!("Cannot create upload: {error}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        file.write_all(bytes)
            .map_err(|error| ApiError::internal(format!("Cannot write upload: {error}")))?;
        file.sync_all()
            .map_err(|error| ApiError::internal(format!("Cannot flush upload: {error}")))?;
    }
    fs::rename(&temporary, &path)
        .map_err(|error| ApiError::internal(format!("Cannot publish upload: {error}")))?;
    Ok(())
}

fn validate(sha: &str) -> Result<(), ApiError> {
    if valid_sha256(sha) {
        Ok(())
    } else {
        Err(ApiError::invalid(
            "Attachment names must be lowercase 64-character SHA-256 hex digests.",
        ))
    }
}

fn verify(path: &Path, sha: &str) -> Result<(), ApiError> {
    let metadata = fs::metadata(path)
        .map_err(|error| ApiError::internal(format!("Cannot inspect attachment: {error}")))?;
    if metadata.len() > MAX_BYTES {
        return Err(ApiError::conflict("Attachment exceeds the size limit."));
    }
    let bytes = fs::read(path)
        .map_err(|error| ApiError::internal(format!("Cannot verify attachment: {error}")))?;
    if digest(&bytes) == sha {
        Ok(())
    } else {
        Err(ApiError::conflict(
            "Stored attachment content does not match its SHA-256 name.",
        ))
    }
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
