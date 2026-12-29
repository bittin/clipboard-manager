// #![allow(dead_code)]
// #![allow(unused_macros)]
// #![allow(unused_imports)]

use std::io::IsTerminal;

use app::{AppState, Flags};
use config::{CONFIG_VERSION, Config};
use cosmic::cosmic_config;
use cosmic::cosmic_config::CosmicConfigEntry;
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

mod app;
mod clipboard;
mod clipboard_watcher;
mod config;
mod db;
mod icon;
mod localize;
mod message;
mod navigation;
mod utils;
mod view;

#[allow(unused_imports)]
#[macro_use]
extern crate tracing;

fn setup_logs() {
    // iced warns once for every window event a busy subscription drops, which
    // fills the journal with thousands of lines that nobody can act on.
    let filter_layer = EnvFilter::try_from_default_env().unwrap_or(EnvFilter::new(format!(
        "warn,{}=warn,iced_futures::subscription::tracker=error",
        env!("CARGO_CRATE_NAME")
    )));
    let journal_layer = tracing_journald::layer().ok();

    // The panel forwards an applet's output to the journal, so printing there
    // too would log every line twice.
    // A terminal can inherit the panel's variables, hence the second check.
    let in_panel =
        std::env::var_os("COSMIC_PANEL_SIZE").is_some() && !std::io::stdout().is_terminal();
    let fmt_layer = (journal_layer.is_none() || !in_panel).then(|| fmt::layer().with_target(true));

    tracing_subscriber::registry()
        .with(filter_layer)
        .with(fmt_layer)
        .with(journal_layer)
        .init();
}

fn main() {
    for arg in std::env::args().skip(1) {
        if arg == "-V" || arg == "--version" {
            let version = env!("CARGO_PKG_VERSION");
            let commit = option_env!("CLIPBOARD_MANAGER_COMMIT").unwrap_or("unknown");

            println!("clipboard-manager {version} (commit {commit})");
            return;
        }
    }

    localize::localize();

    setup_logs();

    let (config_handler, config) = match cosmic_config::Config::new(app::APPID, CONFIG_VERSION) {
        Ok(config_handler) => {
            let config = match Config::get_entry(&config_handler) {
                Ok(ok) => ok,
                Err((errs, config)) => {
                    error!("errors loading config: {:?}", errs);
                    config
                }
            };
            (config_handler, config)
        }
        Err(err) => {
            error!("failed to create config handler: {}", err);
            std::process::exit(1);
        }
    };

    let flags = Flags {
        config_handler,
        config,
    };

    if let Err(e) = cosmic::applet::run::<AppState<db::DbSqlite>>(flags) {
        error!("{e}");
        std::process::exit(1);
    }
}
