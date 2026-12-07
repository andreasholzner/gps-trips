//! US-36/US-37/US-51/US-89: one-off CLI reconciling the whole trip archive into a
//! QMapShack database (ADR-0022), run manually or from the owner's own
//! scheduler (cron), never from inside the app (ADR-0014). It reads the
//! archive over its HTTP API, never a database file. All logic lives in
//! `qmapshack::run_export` and is covered by `tests/it/us36_qmapshack_export.rs`,
//! `tests/it/us37_qmapshack_resync.rs` and `tests/it/us51_remote_export.rs` — this
//! file is a thin shell and is not unit-tested, the same policy as the other
//! CLIs.
//!
//! Usage: `qmapshack_export [--config <path>] [--debug|-d]`
//!
//! The archive URL, an optional password command, the target database path
//! and the folder mapping come from the config file — by default
//! `~/.config/trip-archive/qmapshack_export.toml`; see
//! `server/qmapshack/config.rs` for its shape. Without a password command the
//! password is asked for, unechoed. A collection template that can share a
//! top folder with the trips' is warned about first; in a terminal the owner
//! is asked whether to go on, a run from cron stops (US-89).

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use trip_archive::progress::Progress;
use trip_archive::server::archive_client;
use trip_archive::server::qmapshack::{self, config::ExportConfig};

const USAGE: &str = "usage: qmapshack_export [--config <path>] [--debug|-d]";

struct Args {
    config_path: Option<PathBuf>,
    debug: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut config_path = None;
    let mut debug = false;

    let mut raw = std::env::args().skip(1);
    while let Some(arg) = raw.next() {
        match arg.as_str() {
            "--debug" | "-d" => debug = true,
            "--config" if config_path.is_none() => {
                config_path = Some(PathBuf::from(raw.next().ok_or(USAGE)?));
            }
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(Args { config_path, debug })
}

fn load_config(path: Option<PathBuf>) -> Result<ExportConfig, String> {
    let path = match path {
        Some(path) => path,
        None => ExportConfig::default_path().map_err(|e| e.to_string())?,
    };
    ExportConfig::load(&path).map_err(|e| format!("FAILED to load config {}: {e}", path.display()))
}

/// Ask a yes/no question on the terminal; anything but "y"/"yes" is no.
fn confirm(question: &str) -> bool {
    eprint!("{question}");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };

    // ADR-0022 wants each per-item decision logged; binaries don't inherit
    // main.rs's tracing setup, so initialize it here.
    let default_filter = if args.debug {
        "trip_archive=debug"
    } else {
        "trip_archive=info"
    };
    // The log lines clear the progress line out of their way (US-116).
    let progress = Progress::stderr();
    let logs = progress.clone();
    tracing_subscriber::fmt()
        .with_writer(move || logs.log_writer())
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| default_filter.into()),
        )
        .init();

    let cfg = match load_config(args.config_path) {
        Ok(cfg) => cfg,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(warning) = cfg.collection_folder_overlap() {
        eprintln!("WARNING: {warning}.");
        // From cron nobody can answer, so the run stops there.
        if !std::io::stdin().is_terminal() || !confirm("Export anyway? [y/N] ") {
            eprintln!("Nothing exported.");
            return ExitCode::FAILURE;
        }
    }
    let password = match archive_client::read_password(cfg.password_command.as_deref()) {
        Ok(password) => password,
        Err(e) => {
            eprintln!("FAILED: could not read the password: {e}");
            return ExitCode::FAILURE;
        }
    };

    let result = qmapshack::run_export(&cfg.url, &password, &cfg, &progress).await;
    progress.finish();
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(e) => {
            eprintln!("FAILED: {e:#}");
            return ExitCode::FAILURE;
        }
    };

    println!(
        "Done: {} inserted, {} updated, {} removed, {} skipped, {} failed.",
        outcome.inserted, outcome.updated, outcome.removed, outcome.skipped, outcome.failed
    );
    if outcome.failed > 0 {
        eprintln!(
            "FAILED to export {} item(s) — see the log above; rerunning retries them.",
            outcome.failed
        );
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
