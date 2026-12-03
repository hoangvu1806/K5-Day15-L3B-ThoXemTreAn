mod ai;
mod api;
mod ask;
mod auth;
mod cli;
mod domain;
mod game;
mod store;
mod tts;

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use clap::Parser;
use domain::*;
use serde_json::json;
use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

pub struct ApiError(StatusCode, String);
pub type ApiResult<T> = Result<T, ApiError>;
impl ApiError {
    pub fn new(code: u16, message: impl Into<String>) -> Self {
        Self(
            StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            message.into(),
        )
    }
    pub fn internal() -> Self {
        Self::new(500, "Máy chủ đang bận")
    }
}
impl From<anyhow::Error> for ApiError {
    fn from(_: anyhow::Error) -> Self {
        tracing::warn!("backend operation failed");
        Self::internal()
    }
}
impl From<sqlx::Error> for ApiError {
    fn from(_: sqlx::Error) -> Self {
        tracing::warn!("database operation failed");
        Self::internal()
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail":self.1}))).into_response()
    }
}
pub struct State {
    content: Content,
    model: Arc<ai::Gateway>,
    store: store::Store,
    accounts: auth::Accounts,
    show_drafts: bool,
    safe_mode: bool,
    http: reqwest::Client,
}
impl State {
    async fn new() -> anyhow::Result<Self> {
        Ok(Self {
            content: Content::load(&PathBuf::from(env("GROWSAFE_DATA_DIR", "data")))?,
            model: Arc::new(ai::Gateway::new()?),
            store: store::Store::new().await?,
            accounts: auth::Accounts::open().await?,
            show_drafts: flag("GROWSAFE_SHOW_DRAFT_SCENES"),
            safe_mode: flag("SAFE_MODE"),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()?,
        })
    }
}

#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Option<cli::Command>,
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "growsafe=info".into()),
        )
        .with_writer(std::io::stderr)
        .json()
        .init();
    use cli::Command::*;
    let command = Args::parse().command.unwrap_or(Serve);
    match command {
        Check { file } => return cli::check(&file),
        Score { file } => return cli::score(&file),
        Healthcheck => {
            reqwest::Client::new()
                .get(format!("http://127.0.0.1:{}/health", env("PORT", "6161")))
                .timeout(Duration::from_secs(3))
                .send()
                .await?
                .error_for_status()?;
            return Ok(());
        }
        _ => {}
    }
    let app = Arc::new(State::new().await?);
    match command {
        Serve => {
            let bind = format!(
                "{}:{}",
                env("GROWSAFE_BIND", "127.0.0.1"),
                env("PORT", "6161")
            );
            let listener = tokio::net::TcpListener::bind(&bind).await?;
            tracing::info!(%bind,"GrowSafe listening");
            tokio::spawn(async {
                let mut timer = tokio::time::interval(Duration::from_secs(300));
                loop {
                    timer.tick().await;
                    tts::prune_cache().await;
                }
            });
            axum::serve(
                listener,
                api::router(app).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown())
            .await?;
        }
        Chat { text } => {
            let usage = Arc::new(ai::Usage::default());
            let mut out = api::chat(&app, &json!({"text":text}), usage.clone()).await;
            out["usage"] = usage.json();
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Eval {
            file,
            sample,
            output,
        } => cli::eval(&app, &file, sample, output).await?,
        Simulate { sample, output } => cli::simulate(&app, sample, output).await?,
        MigrateSqlite { file } => cli::migrate(&file, &app).await?,
        _ => unreachable!(),
    }
    Ok(())
}
async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {_ = terminate.recv()=>{},_ = tokio::signal::ctrl_c()=>{}}
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
