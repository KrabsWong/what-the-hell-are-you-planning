//! Blocking HTTPS client for the Cloudflare Worker API.
//!
//! Only the persistence worker and history reader threads use this client, so
//! UI rendering never waits on the network. The bearer token is attached per
//! request and is never included in error messages.

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::time::Duration;

#[derive(Clone)]
pub(crate) struct RemoteApi {
    client: reqwest::blocking::Client,
    base: String,
    token: String,
}

#[derive(Debug, Clone)]
pub(crate) struct RemoteError {
    pub status: Option<u16>,
    pub message: String,
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl RemoteError {
    pub(crate) fn is_conflict(&self) -> bool {
        self.status == Some(409)
    }

    fn is_transient(&self) -> bool {
        self.status.is_none_or(is_transient_status)
    }
}

fn is_transient_status(code: u16) -> bool {
    matches!(code, 429 | 502..=504 | 520..=526)
}

fn retry_transient<T>(
    mut op: impl FnMut() -> Result<T, RemoteError>,
) -> Result<T, RemoteError> {
    let mut attempt = 0u32;
    loop {
        match op() {
            Ok(value) => return Ok(value),
            Err(error) if attempt < 2 && error.is_transient() => {
                attempt += 1;
                std::thread::sleep(Duration::from_secs(u64::from(attempt)));
            }
            Err(error) => return Err(error),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CommitResponse {
    pub server_rev: u64,
    #[serde(default)]
    pub already_durable: bool,
}

impl RemoteApi {
    pub(crate) fn new(base: &str, token: &str) -> Result<Self, String> {
        let base = base.trim().trim_end_matches('/').to_owned();
        reqwest::Url::parse(&base).map_err(|error| format!("Invalid remote API URL: {error}"))?;
        if token.trim().is_empty() {
            return Err("Remote API token is empty.".into());
        }
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(180))
            .gzip(true)
            .user_agent("what-the-hell-are-you-planning")
            .build()
            .map_err(|error| format!("Cannot build remote HTTP client: {error}"))?;
        Ok(Self {
            client,
            base,
            token: token.trim().to_owned(),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn send(
        &self,
        request: reqwest::blocking::RequestBuilder,
    ) -> Result<reqwest::blocking::Response, RemoteError> {
        let response = request
            .bearer_auth(&self.token)
            .send()
            .map_err(|error| RemoteError {
                status: error.status().map(|status| status.as_u16()),
                message: format!("Remote request failed: {error}"),
            })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let code = status.as_u16();
        let detail = response.text().unwrap_or_default();
        let detail = detail.trim();
        let message = if code == 401 {
            "Remote authentication failed; check auth_token in remote-config.json.".to_owned()
        } else if code == 409 {
            "The remote workspace changed on another device; refresh and retry.".to_owned()
        } else if detail.is_empty() {
            format!("Remote request failed with HTTP {code}.")
        } else {
            format!("Remote request failed with HTTP {code}: {detail}")
        };
        Err(RemoteError {
            status: Some(code),
            message,
        })
    }

    pub(crate) fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, RemoteError> {
        self.get_json_timeout(path, Duration::from_secs(45))
    }

    fn get_json_timeout<T: DeserializeOwned>(
        &self,
        path: &str,
        timeout: Duration,
    ) -> Result<T, RemoteError> {
        retry_transient(|| {
            let response = self.send(self.client.get(self.url(path)).timeout(timeout))?;
            response.json::<T>().map_err(|error| RemoteError {
                status: None,
                message: format!("Invalid remote response for {path}: {error}"),
            })
        })
    }

    pub(crate) fn get_value(&self, path: &str) -> Result<Value, RemoteError> {
        self.get_json(path)
    }

    pub(crate) fn post_json<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> Result<T, RemoteError> {
        self.post_json_timeout(path, body, Duration::from_secs(45))
    }

    fn post_json_timeout<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
        timeout: Duration,
    ) -> Result<T, RemoteError> {
        let response = self.send(self.client.post(self.url(path)).timeout(timeout).json(body))?;
        response.json::<T>().map_err(|error| RemoteError {
            status: None,
            message: format!("Invalid remote response for {path}: {error}"),
        })
    }

    pub(crate) fn health(&self) -> Result<Value, RemoteError> {
        self.get_json_timeout("/v1/health", Duration::from_secs(10))
    }

    pub(crate) fn register_device(&self, name: &str, platform: &str) -> Result<Value, RemoteError> {
        self.post_json_timeout(
            "/v1/devices/register",
            &serde_json::json!({ "name": name, "platform": platform }),
            Duration::from_secs(15),
        )
    }

    pub(crate) fn bootstrap(&self) -> Result<Value, RemoteError> {
        self.get_json_timeout("/v1/bootstrap", Duration::from_secs(180))
    }

    pub(crate) fn changes(&self, since: u64) -> Result<Value, RemoteError> {
        self.get_json_timeout(
            &format!("/v1/changes?since={since}"),
            Duration::from_secs(15),
        )
    }

    pub(crate) fn commit(&self, body: &Value) -> Result<CommitResponse, RemoteError> {
        retry_transient(|| self.post_json("/v1/commit", body))
    }

    pub(crate) fn run_body(&self, run_id: u64) -> Result<Value, RemoteError> {
        self.get_value(&format!("/v1/runs/{run_id}/body"))
    }

    pub(crate) fn automation_activity(&self, path: &str) -> Result<Value, RemoteError> {
        self.get_value(path)
    }

    pub(crate) fn acquire_lease(
        &self,
        automation_id: u64,
        trigger_key: &str,
        device_id: u32,
        ttl_sec: u64,
    ) -> Result<Value, RemoteError> {
        self.post_json_timeout(
            "/v1/leases/acquire",
            &serde_json::json!({
                "automation_id": automation_id,
                "trigger_key": trigger_key,
                "device_id": device_id,
                "ttl_sec": ttl_sec,
            }),
            Duration::from_secs(8),
        )
    }

    pub(crate) fn renew_lease(
        &self,
        automation_id: u64,
        trigger_key: &str,
        device_id: u32,
        ttl_sec: u64,
    ) -> Result<Value, RemoteError> {
        self.post_json_timeout(
            "/v1/leases/renew",
            &serde_json::json!({
                "automation_id": automation_id,
                "trigger_key": trigger_key,
                "device_id": device_id,
                "ttl_sec": ttl_sec,
            }),
            Duration::from_secs(8),
        )
    }

    pub(crate) fn release_lease(
        &self,
        automation_id: u64,
        trigger_key: &str,
        device_id: u32,
    ) -> Result<Value, RemoteError> {
        self.post_json_timeout(
            "/v1/leases/release",
            &serde_json::json!({
                "automation_id": automation_id,
                "trigger_key": trigger_key,
                "device_id": device_id,
            }),
            Duration::from_secs(8),
        )
    }

    pub(crate) fn attachment_head(&self, sha256: &str) -> Result<bool, RemoteError> {
        retry_transient(|| {
            let response = self
                .client
                .head(self.url(&format!("/v1/attachments/{sha256}")))
                .timeout(Duration::from_secs(15))
                .bearer_auth(&self.token)
                .send()
                .map_err(|error| RemoteError {
                    status: error.status().map(|status| status.as_u16()),
                    message: format!("Remote request failed: {error}"),
                })?;
            match response.status().as_u16() {
                200..=299 => Ok(true),
                404 => Ok(false),
                code => Err(RemoteError {
                    status: Some(code),
                    message: format!("Remote attachment probe failed with HTTP {code}."),
                }),
            }
        })
    }

    pub(crate) fn attachment_get(&self, sha256: &str) -> Result<Vec<u8>, RemoteError> {
        retry_transient(|| {
            let response = self.send(
                self.client
                    .get(self.url(&format!("/v1/attachments/{sha256}")))
                    .timeout(Duration::from_secs(120)),
            )?;
            response
                .bytes()
                .map(|bytes| bytes.to_vec())
                .map_err(|error| RemoteError {
                    status: None,
                    message: format!("Cannot read remote attachment: {error}"),
                })
        })
    }

    pub(crate) fn attachment_put(
        &self,
        sha256: &str,
        bytes: &[u8],
        media_type: &str,
        extension: &str,
    ) -> Result<(), RemoteError> {
        retry_transient(|| {
            let request = self
                .client
                .put(self.url(&format!("/v1/attachments/{sha256}")))
                .timeout(Duration::from_secs(120))
                .header("Content-Type", media_type)
                .header("X-Attachment-Ext", extension)
                .body(bytes.to_vec());
            self.send(request).map(|_| ())
        })
    }
}
