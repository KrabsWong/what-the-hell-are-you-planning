//! Content-addressed server attachment storage under `<data_dir>/attachments/`.

use crate::error::ApiError;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub const MAX_BYTES: u64 = planning_core::attachments::MAX_BYTES;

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
