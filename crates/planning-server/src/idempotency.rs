//! Bounded TTL/LRU idempotency cache for mutating command endpoints.

use crate::runtime::AppState;
use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header::CONTENT_TYPE},
    middleware::Next,
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

pub const HEADER: &str = "idempotency-key";
pub const MAX_ENTRIES: usize = 1024;
pub const TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone)]
struct CachedResponse {
    status: StatusCode,
    content_type: Option<String>,
    body: Bytes,
    stored: Instant,
}

#[derive(Default)]
pub struct IdempotencyCache {
    entries: HashMap<String, CachedResponse>,
    order: VecDeque<String>,
}

impl IdempotencyCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&mut self, key: &str) -> Option<CachedResponse> {
        let entry = self.entries.get(key)?.clone();
        if entry.stored.elapsed() > TTL {
            self.entries.remove(key);
            return None;
        }
        Some(entry)
    }

    fn put(&mut self, key: String, response: CachedResponse) {
        let now = Instant::now();
        while let Some(oldest) = self.order.front().cloned() {
            let expired = self
                .entries
                .get(&oldest)
                .is_some_and(|entry| now.duration_since(entry.stored) > TTL);
            if self.entries.len() >= MAX_ENTRIES || expired {
                self.order.pop_front();
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        if self.entries.insert(key.clone(), response).is_none() {
            self.order.push_back(key);
        }
    }
}

pub async fn middleware(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    if !is_mutating(request.method()) {
        return next.run(request).await;
    }
    let Some(key) = request
        .headers()
        .get(HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return next.run(request).await;
    };
    let cache_key = format!("{} {} {key}", request.method(), request.uri().path());
    if let Some(cached) = state
        .idempotency
        .lock()
        .expect("idempotency cache poisoned")
        .get(&cache_key)
    {
        let mut response = Response::new(Body::from(cached.body));
        *response.status_mut() = cached.status;
        if let Some(content_type) = cached.content_type
            && let Ok(value) = content_type.parse()
        {
            response.headers_mut().insert(CONTENT_TYPE, value);
        }
        response
            .headers_mut()
            .insert("x-idempotent-replay", "true".parse().unwrap());
        return response;
    }

    let response = next.run(request).await;
    if !response.status().is_success() {
        return response;
    }
    let status = response.status();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let (parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_RESPONSE_BYTES).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    state
        .idempotency
        .lock()
        .expect("idempotency cache poisoned")
        .put(
            cache_key,
            CachedResponse {
                status,
                content_type: content_type.clone(),
                body: bytes.clone(),
                stored: Instant::now(),
            },
        );
    let mut response = Response::from_parts(parts, Body::from(bytes));
    if let Some(content_type) = content_type
        && let Ok(value) = content_type.parse()
    {
        response.headers_mut().insert(CONTENT_TYPE, value);
    }
    response
}

fn is_mutating(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}
