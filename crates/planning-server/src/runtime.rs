//! Boot sequence, shared state, and the background scheduler thread.

use crate::{
    attachments::AttachmentBackend,
    config::ServerConfig,
    engine::{Engine, SideEffect},
    error::ApiError,
    events::EventsHub,
    idempotency::IdempotencyCache,
    telegram::{ReqwestTelegramApi, TelegramApi, TelegramBot, TelegramWorker},
};
use agent_runtime::{notification as notification_runtime, report_publish as publish_runtime};
use std::{
    sync::{
        Arc, Mutex, OnceLock,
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
    pub attachments: Arc<AttachmentBackend>,
    pub idempotency: Arc<Mutex<IdempotencyCache>>,
    /// Set during boot when `telegram.enabled` is true. The webhook route uses
    /// it to feed updates; polling mode uses it through [`TelegramWorker`].
    pub telegram: OnceLock<Arc<TelegramBot>>,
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

    /// Run a blocking `Engine` operation — including its Cloudflare D1 commit —
    /// on the blocking pool. Holding the engine mutex across a slow remote call
    /// on a Tokio worker would starve the runtime and delay `/v1/health`.
    pub async fn run_engine<T, F>(&self, task: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Engine, &EventsHub) -> Result<T, ApiError> + Send + 'static,
    {
        let engine = Arc::clone(&self.engine);
        let hub = Arc::clone(&self.hub);
        tokio::task::spawn_blocking(move || {
            let mut engine = engine
                .lock()
                .map_err(|_| ApiError::internal("Server state is unavailable."))?;
            task(&mut engine, &hub)
        })
        .await
        .map_err(|error| ApiError::internal(format!("Engine task failed: {error}")))?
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
    _telegram: Option<TelegramWorker>,
}

impl ServerRuntime {
    pub fn boot(config: ServerConfig) -> Result<Self, String> {
        Self::boot_with_telegram_api(config, None)
    }

    /// Boot with an optional transport override. Integration tests inject a
    /// deterministic [`TelegramApi`] while the binary always builds the real
    /// Bot API client from [`ServerConfig::telegram`].
    pub fn boot_with_telegram_api(
        config: ServerConfig,
        telegram_api: Option<Arc<dyn TelegramApi>>,
    ) -> Result<Self, String> {
        let token = config.auth_token()?;
        let hub = Arc::new(EventsHub::new());
        let attachments = Arc::new(
            AttachmentBackend::from_config(&config)
                .map_err(|error| format!("Cannot initialize attachment storage: {error}"))?,
        );
        let engine = Engine::boot(config.clone(), &hub, attachments.clone())
            .map_err(|error| error.error)?;
        let engine = Arc::new(Mutex::new(engine));
        let hub_for_worker = hub.clone();
        let telegram_mode = config.telegram.mode;
        let telegram_enabled = config.telegram.enabled;
        let telegram_bot = if telegram_enabled {
            let api: Arc<dyn TelegramApi> = match telegram_api {
                Some(api) => api,
                None => Arc::new(ReqwestTelegramApi::new(&config.telegram)?),
            };
            Some(Arc::new(TelegramBot::new(
                api,
                config.telegram.clone(),
                engine.clone(),
                hub.clone(),
                config.data_dir.clone(),
                attachments.clone(),
            )?))
        } else {
            None
        };
        let state = Arc::new(AppState {
            config: Arc::new(config),
            token: Arc::new(token),
            hub: hub.clone(),
            engine,
            attachments,
            idempotency: Arc::new(Mutex::new(IdempotencyCache::new())),
            telegram: OnceLock::new(),
        });
        if let Some(bot) = telegram_bot.as_ref() {
            let _ = state.telegram.set(bot.clone());
        }
        let telegram_worker = match telegram_bot {
            Some(bot) => Some(
                TelegramWorker::start(bot, telegram_mode)
                    .map_err(|error| format!("Cannot start Telegram worker: {error}"))?,
            ),
            None => None,
        };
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
            _telegram: telegram_worker,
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
