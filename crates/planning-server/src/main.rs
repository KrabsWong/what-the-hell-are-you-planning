use planning_server::{ServerConfig, ServerRuntime};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("planning_server=info,tower_http=info")),
        )
        .with_target(false)
        .init();

    let config = match ServerConfig::load_from_process() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("planning-server configuration error: {error}");
            std::process::exit(2);
        }
    };
    let runtime = match ServerRuntime::boot(config) {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("planning-server startup failed: {error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = runtime.serve().await {
        eprintln!("planning-server stopped: {error}");
        std::process::exit(1);
    }
}
