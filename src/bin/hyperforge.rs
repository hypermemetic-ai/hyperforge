//! hyperforge: the daemon binary.
//!
//! Serves one `HyperforgeService` over Layers on a
//! loopback WebSocket on `--port` (default 44104).

use std::path::PathBuf;

use clap::Parser;

use hyperforge::v5::service::HyperforgeService;

/// CLI arguments for the hyperforge daemon.
#[derive(Parser, Debug)]
#[command(name = "hyperforge")]
#[command(about = "Hyperforge daemon — Plexus Layers on --port")]
struct Args {
    /// Port for the WebSocket server. Defaults to 44104 (CONTRACTS D1).
    #[arg(short, long, default_value = "44104")]
    port: u16,

    /// Retained for older launchers. The daemon always speaks Layers.
    #[arg(long, hide = true)]
    layers_only: bool,

    /// Config directory. Defaults to `~/.config/hyperforge/`. Created if
    /// missing.
    #[arg(long)]
    config_dir: Option<PathBuf>,

    /// State directory: pipeline runs, attempts, outputs and logs
    /// (HYPERFORGE-22). Defaults to `~/.local/state/hyperforge/`
    /// (`$XDG_STATE_HOME/hyperforge`). Created if missing.
    #[arg(long)]
    state_dir: Option<PathBuf>,
}

fn default_config_dir() -> PathBuf {
    dirs::config_dir().map_or_else(
        || PathBuf::from("/tmp/hyperforge"),
        |c| c.join("hyperforge"),
    )
}

fn default_state_dir(config_dir: &std::path::Path) -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .map_or_else(|| config_dir.join("state"), |d| d.join("hyperforge"))
}

fn expand_tilde(p: &std::path::Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    p.to_path_buf()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,hyperforge=info")),
        )
        .with_writer(std::io::stderr)
        .init();

    // Resolve and ensure config dir.
    let config_dir = args
        .config_dir
        .map_or_else(default_config_dir, |p| expand_tilde(&p));
    if let Err(e) = std::fs::create_dir_all(&config_dir) {
        eprintln!(
            "hyperforge-v5: failed to create config dir {}: {e}",
            config_dir.display()
        );
        std::process::exit(1);
    }

    // Pre-bind check: if the port is already in use, fail with a clear
    // diagnostic naming the port. Transport server does this too but its
    // error path is less test-friendly.
    match std::net::TcpListener::bind(("127.0.0.1", args.port)) {
        Ok(l) => drop(l),
        Err(e) => {
            eprintln!("hyperforge-v5: failed to bind port {}: {e}", args.port);
            std::process::exit(1);
        }
    }

    // Resolve config_dir to its canonical absolute form. `canonicalize`
    // requires the path to exist, which `create_dir_all` above guarantees.
    let config_dir = match std::fs::canonicalize(&config_dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "hyperforge-v5: failed to resolve config dir {}: {e}",
                config_dir.display()
            );
            std::process::exit(1);
        }
    };

    let state_dir = args
        .state_dir
        .map_or_else(|| default_state_dir(&config_dir), |p| expand_tilde(&p));
    if let Err(e) = std::fs::create_dir_all(&state_dir) {
        eprintln!(
            "hyperforge-v5: failed to create state dir {}: {e}",
            state_dir.display()
        );
        std::process::exit(1);
    }

    let service = HyperforgeService::with_state_dir(config_dir, &state_dir);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", args.port)).await?;
    tracing::info!(port = args.port, "Hyperforge serving Plexus Layers");
    tokio::select! {
        result = hyperforge::layers::listen(listener, service) => result,
        result = tokio::signal::ctrl_c() => Ok(result?),
    }
}
