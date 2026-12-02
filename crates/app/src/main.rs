use std::sync::Arc;

use anyhow::Result;
use refresher_core::{config::Config, db, settings::GuildSettings, stats};

// Hands freed memory back to the system soon after, so the idle bot doesn't keep holding what a
// busy match night used (glibc's malloc mostly keeps it).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let config = Config::from_env()?;
    tokio::fs::create_dir_all("data").await?;
    let db = db::connect(&config.database_url).await?;
    let bot = refresher_bot::Bot::new(config.clone(), db.clone()).await?;
    let link = bot.link();
    let defaults = GuildSettings::from_config(&config);
    // Fetches each finished match's scoreboard from the Deadlock API, for the public site.
    let deadlock = Arc::new(stats::HttpApi::new(config.deadlock_api_key.clone())?);
    let stats_worker = stats::run(db.clone(), deadlock, link.changes().clone());
    tokio::try_join!(bot.run(), refresher_web::run(config.web, defaults, db, link), stats_worker)?;
    Ok(())
}
