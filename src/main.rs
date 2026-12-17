mod app;
mod registry;
mod ui;

use clap::Parser;
use ratatui::crossterm::event;
use tokio::sync::mpsc;

use crate::app::{App, Msg};
use crate::registry::Registry;

/// Browse a Docker registry (Registry HTTP API v2) from the terminal.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Registry URL, e.g. localhost:5000 or https://registry.example.com
    #[arg(env = "REGISTRY_URL", default_value = "http://localhost:5000")]
    url: String,
    /// Username for Basic auth or token requests
    #[arg(short, long, env = "REGISTRY_USERNAME")]
    user: Option<String>,
    /// Password; prefer the REGISTRY_PASSWORD variable over the flag
    #[arg(short, long, env = "REGISTRY_PASSWORD", hide_env_values = true)]
    password: Option<String>,
    /// Accept invalid TLS certificates (self-signed registries)
    #[arg(short = 'k', long)]
    insecure: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let credentials = match (args.user, args.password) {
        (None, None) => None,
        (user, password) => Some((user.unwrap_or_default(), password.unwrap_or_default())),
    };
    let registry = Registry::new(&args.url, credentials, args.insecure)?;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let input_tx = tx.clone();
    std::thread::spawn(move || {
        while let Ok(event) = event::read() {
            if input_tx.send(Msg::Input(event)).is_err() {
                break;
            }
        }
    });

    let mut terminal = ratatui::init();
    let mut app = App::new(registry, tx);
    let mut result = terminal.draw(|f| ui::draw(f, &app)).map(drop);
    while result.is_ok() {
        let Some(msg) = rx.recv().await else { break };
        app.update(msg);
        // Apply everything already queued before redrawing once.
        while let Ok(msg) = rx.try_recv() {
            app.update(msg);
        }
        if app.quit {
            break;
        }
        result = terminal.draw(|f| ui::draw(f, &app)).map(drop);
    }
    ratatui::restore();
    Ok(result?)
}
