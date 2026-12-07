//! Boot sequence, shared state, and the background scheduler thread.

use crate::{
    config::ServerConfig,
    engine::{Engine, SideEffect},
    error::ApiError,
    events::EventsHub,
    idempotency::IdempotencyCache,
};
use agent_runtime::{notification as notification_runtime, report_publish as publish_runtime};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::net::TcpListener;

pub struct AppState {
    pub config: Arc<ServerConfig>,
    token: Arc<String>,
    pub hub: Arc<EventsHub>,
    pub engine: Arc<Mutex<Engine>>,
    pub idempotency: Arc<Mutex<IdempotencyCache>>,
}

impl AppState {
    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.config.data_dir
    }

    pub fn engine(&self) -> Result<std::sync::MutexGuard<'_, Engine>, ApiError> {
        self.engine
            .lock()
            .map_err(|_| ApiError::internal("Server state is unavailable."))
    }
}

pub struct WorkerGuard {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub struct ServerRuntime {
    pub state: Arc<AppState>,
    _worker: WorkerGuard,
}

impl ServerRuntime {
    pub fn boot(config: ServerConfig) -> Result<Self, String> {
        let token = config.auth_token()?;
        let hub = Arc::new(EventsHub::new());
        let engine = Engine::boot(config.clone(), &hub).map_err(|error| error.error)?;
        let hub_for_worker = hub.clone();
        let state = Arc::new(AppState {
            config: Arc::new(config),
            token: Arc::new(token),
            hub: hub.clone(),
            engine: Arc::new(Mutex::new(engine)),
            idempotency: Arc::new(Mutex::new(IdempotencyCache::new())),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let worker_state = state.clone();
        let worker_stop = stop.clone();
        let handle = thread::Builder::new()
            .name("planning-server-worker".into())
            .spawn(move || worker_loop(worker_state, hub_for_worker, worker_stop))
            .map_err(|error| format!("Cannot start scheduler worker: {error}"))?;
        Ok(Self {
            state,
            _worker: WorkerGuard {
                stop,
                handle: Some(handle),
            },
        })
    }

    pub fn router(&self) -> axum::Router {
        crate::router(self.state.clone())
    }

    /// Bind the configured address and serve until shutdown.
    pub async fn serve(self) -> Result<(), String> {
        let address = self.state.config.listen_addr()?;
        let listener = TcpListener::bind(address)
            .await
            .map_err(|error| format!("Cannot bind {address}: {error}"))?;
        tracing::info!(%address, "planning-server listening");
        let app = self.router();
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_signal())
            .await
            .map_err(|error| format!("Server stopped: {error}"))
    }
}

fn worker_loop(state: Arc<AppState>, hub: Arc<EventsHub>, stop: Arc<AtomicBool>) {
    let mut last_heartbeat = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(60));
        let effects = match state.engine.lock() {
            Ok(mut engine) => engine.tick(&hub),
            Err(_) => {
                tracing::error!("engine lock poisoned; scheduler stopped");
                break;
            }
        };
        match effects {
            Ok(effects) => {
                for effect in effects {
                    match effect {
                        SideEffect::Publish(publication) => {
                            spawn_publication(state.clone(), hub.clone(), publication);
                        }
                        SideEffect::Notify(id) => {
                            spawn_notification(state.clone(), hub.clone(), id);
                        }
                    }
                }
            }
            Err(error) => {
                tracing::warn!(error = %error.error, code = %error.code, "scheduler tick failed");
            }
        }
        if last_heartbeat.elapsed() >= Duration::from_secs(15) {
            hub.heartbeat();
            last_heartbeat = Instant::now();
        }
    }
}

fn spawn_publication(
    state: Arc<AppState>,
    hub: Arc<EventsHub>,
    publication: publish_runtime::Publication,
) {
    let id = publication.id.clone();
    thread::Builder::new()
        .name(format!("publish-{id}"))
        .spawn(move || {
            let (tx, _rx) = std::sync::mpsc::channel();
            let outcome = publish_runtime::publish(state.config.report_git_dir(), publication, &tx);
            if let Ok(mut engine) = state.engine.lock() {
                if let Err(error) = engine.finish_publication(&hub, &id, outcome) {
                    tracing::warn!(error = %error.error, "cannot record publication outcome");
                }
            }
        })
        .ok();
}

fn spawn_notification(state: Arc<AppState>, hub: Arc<EventsHub>, id: String) {
    thread::Builder::new()
        .name(format!("notify-{id}"))
        .spawn(move || {
            let snapshot = state
                .engine
                .lock()
                .ok()
                .and_then(|engine| engine.notification_snapshot(&id).ok());
            let Some((job, config)) = snapshot else {
                return;
            };
            let outcome = notification_runtime::send(&job, &config);
            if let Ok(mut engine) = state.engine.lock() {
                if let Err(error) = engine.finish_notification(&hub, &id, outcome) {
                    tracing::warn!(error = %error.error, "cannot record notification outcome");
                }
            }
        })
        .ok();
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
