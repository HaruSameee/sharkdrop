use std::{io::IsTerminal, path::PathBuf, process::ExitCode, time::Duration};

use sharkdrop::{App, config::Config, db, router, uploads};
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "\
使い方:
  sharkdrop serve  [-c sharkdrop.toml]            サーバーを動かす
  sharkdrop invite [-c sharkdrop.toml] [--admin]  招待リンクを1つ作る（7日間、1回だけ使える）";

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let mut path = PathBuf::from("sharkdrop.toml");
    let mut admin = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" => path = args.next().ok_or(USAGE)?.into(),
            "--admin" if command == "invite" => admin = true,
            _ => return Err(USAGE.into()),
        }
    }
    if !matches!(command.as_str(), "serve" | "invite") {
        return Err(USAGE.into());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let app = App::open(Config::parse(&text)?).await?;

    if command == "invite" {
        let code = db::create_invite(&app.db, admin, "コマンドから作成", 7).await?;
        println!("{}", app.url(&format!("join/{code}")));
        return Ok(());
    }

    uploads::clean_tmp(&app).await?;
    let janitor = app.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            if let Err(e) = uploads::expire(&janitor).await {
                tracing::error!("cleanup: {e}");
            }
        }
    });

    let listener = tokio::net::TcpListener::bind(app.config.bind).await?;
    tracing::info!("{} -> {}", app.config.public_url, app.config.bind);
    let mut term = signal(SignalKind::terminate())?;
    axum::serve(listener, router(app))
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        })
        .await?;
    Ok(())
}
