use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use gog_core::catalog::{self, CatalogQuery, Sort};
use gog_core::saves::{self, PathContext, Resolution, SyncOptions, SyncReport, SyncStatus};
use gog_core::{auth, installed, store, AuthClient, InstalledGame, Session};

#[derive(Parser)]
#[command(name = "galaxy-rs", about = "Open-source GOG client (CLI)")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Log in to GOG through the browser.
    Login {
        /// Authorization code or the full redirect URL, to skip the prompt.
        #[arg(long)]
        code: Option<String>,
    },
    /// Forget the saved login.
    Logout,
    /// List owned games.
    Library {
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// List installed games.
    Installed,
    /// Register a folder containing a GOG game (one with a goggame-*.info file).
    AddInstall { dir: PathBuf },
    /// Show a game's save folders and its cloud files.
    SaveInfo { id: u64 },
    /// Sync a game's cloud saves.
    Sync {
        id: u64,
        /// Show what would change without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// How to resolve conflicts (default: stop and report them).
        #[arg(long, value_enum)]
        keep: Option<Keep>,
    },
    /// Sync saves, play the game, then sync again (like Galaxy).
    Play { id: u64 },
    /// Browse or search the GOG store.
    Store {
        /// Search text (omit to browse).
        search: Option<String>,
        #[arg(long, value_enum, default_value = "trending")]
        sort: StoreSort,
        #[arg(long, default_value_t = 1)]
        page: u32,
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Show a store product page.
    Product {
        id: u64,
        /// Print JSON instead of a summary.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum StoreSort {
    Trending,
    Bestselling,
    New,
    Discounted,
}

#[derive(Clone, Copy, ValueEnum)]
enum Keep {
    Local,
    Cloud,
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Login { code } => login(code).await,
        Command::Logout => {
            store::clear_tokens().await?;
            println!("Logged out.");
            Ok(())
        }
        Command::Library { json } => library(json).await,
        Command::Installed => {
            for g in installed::installed_games().await? {
                let cloud = if g.client_id.is_some() { "" } else { " (no client id)" };
                println!("{:>12}  {}  [{}]{}", g.id, g.name, g.path.display(), cloud);
            }
            Ok(())
        }
        Command::AddInstall { dir } => {
            let dir = dir.canonicalize().with_context(|| format!("{} not found", dir.display()))?;
            match installed::add_manual_install(&dir).await? {
                Some(g) => println!("Added {} ({}).", g.name, g.id),
                None => bail!("no goggame-*.info file in {}", dir.display()),
            }
            Ok(())
        }
        Command::SaveInfo { id } => save_info(id).await,
        Command::Sync { id, dry_run, keep } => {
            let resolution = match keep {
                None => Resolution::Ask,
                Some(Keep::Local) => Resolution::KeepLocal,
                Some(Keep::Cloud) => Resolution::KeepCloud,
            };
            let mut session = session().await?;
            let game = installed_game(id).await?;
            sync(&mut session, &game, SyncOptions { resolution, dry_run }).await?;
            Ok(())
        }
        Command::Play { id } => play(id).await,
        Command::Store { search, sort, page, json } => {
            let sort = match sort {
                StoreSort::Trending => Sort::Trending,
                StoreSort::Bestselling => Sort::Bestselling,
                StoreSort::New => Sort::New,
                StoreSort::Discounted => Sort::Discounted,
            };
            store_page(CatalogQuery { search, sort, page }, json).await
        }
        Command::Product { id, json } => product(id, json).await,
    }
}

async fn session() -> Result<Session> {
    Session::load()
        .await?
        .ok_or(gog_core::Error::NotLoggedIn)
        .context("run `galaxy-rs login` first")
}

async fn installed_game(id: u64) -> Result<InstalledGame> {
    Ok(installed::find_installed(id)
        .await?
        .ok_or(gog_core::Error::NotInstalled(id))?)
}

async fn login(code: Option<String>) -> Result<()> {
    let input = match code {
        Some(c) => c,
        None => {
            println!("Open this URL and log in:\n\n  {}\n", auth::login_url());
            println!("You'll land on a mostly blank page. Copy its full URL (it contains `code=`) and paste it here.");
            print!("> ");
            io::stdout().flush()?;
            let mut line = String::new();
            io::stdin().lock().read_line(&mut line)?;
            line
        }
    };
    let code = auth::extract_code(&input)?;
    let tokens = AuthClient::default()
        .exchange_code(&code)
        .await
        .context("exchanging login code")?;
    store::save_tokens(&tokens).await?;
    println!("Logged in as user {}.", tokens.user_id);
    Ok(())
}

async fn library(json: bool) -> Result<()> {
    let games = session().await?.library().await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&games)?);
        return Ok(());
    }
    for g in &games {
        let p = &g.platforms;
        let os: String = [(p.windows, 'W'), (p.mac, 'M'), (p.linux, 'L')]
            .iter()
            .map(|&(on, c)| if on { c } else { '-' })
            .collect();
        println!("{:>12}  {}  {}", g.id, os, g.title);
    }
    println!("\n{} games", games.len());
    Ok(())
}

async fn save_info(id: u64) -> Result<()> {
    let mut session = session().await?;
    let game = installed_game(id).await?;
    let (client_id, config, locations) = saves::save_locations(&mut session, &game, &PathContext::native()).await?;
    println!("{} (client {client_id})", game.name);
    if !config.enabled {
        println!("Cloud saves are not supported for this game.");
        return Ok(());
    }
    for loc in &locations {
        println!("  {:<12} {}", loc.name, loc.path.display());
    }
    let creds = session.game_credentials(id).await?;
    let token = session.game_token(&creds).await?;
    let user_id = session.tokens().user_id.clone();
    let files = saves::cloud::CloudStorage::new(session.http().clone(), &user_id, &creds.client_id, token)
        .list()
        .await?;
    println!("\n{} file(s) in the cloud:", files.len());
    for f in files {
        println!("  {}  {}  {}", f.last_modified.as_deref().unwrap_or("?"), f.hash, f.name);
    }
    Ok(())
}

async fn sync(session: &mut Session, game: &InstalledGame, opts: SyncOptions) -> Result<SyncReport> {
    let report = saves::sync_game(session, game, &PathContext::native(), opts).await?;
    print_report(&report);
    Ok(report)
}

fn print_report(report: &SyncReport) {
    match report.status {
        SyncStatus::Disabled => println!("This game has no cloud saves."),
        SyncStatus::Conflict => {
            println!("Save conflict: these files changed both here and in the cloud since the last sync:");
            for c in &report.conflicts {
                let when = |t: Option<chrono::DateTime<chrono::Utc>>, exists| match (exists, t) {
                    (false, _) => "deleted".to_owned(),
                    (true, Some(t)) => t.format("%Y-%m-%d %H:%M UTC").to_string(),
                    (true, None) => "?".to_owned(),
                };
                println!(
                    "  {}/{}  local: {}  cloud: {}",
                    c.location,
                    c.path,
                    when(c.local_modified, c.local_exists),
                    when(c.cloud_modified, c.cloud_exists)
                );
            }
            println!("Nothing was changed. Re-run with --keep local or --keep cloud.");
        }
        SyncStatus::Synced | SyncStatus::Planned => {
            let verb = if report.status == SyncStatus::Planned { "Would" } else { "Did" };
            if report.changes.is_empty() {
                println!("Saves are up to date.");
            }
            for c in &report.changes {
                println!("  {verb} {:?}: {}/{}", c.action, c.location, c.path);
            }
        }
    }
}

async fn play(id: u64) -> Result<()> {
    let mut session = session().await?;
    let game = installed_game(id).await?;

    println!("Syncing saves before launch...");
    if sync(&mut session, &game, SyncOptions::default()).await?.status == SyncStatus::Conflict {
        bail!("resolve the conflict with `galaxy-rs sync {id} --keep local|cloud` first");
    }

    println!("Starting {}...", game.name);
    let g = game.clone();
    tokio::task::spawn_blocking(move || gog_core::launch::run_and_wait(&g)).await??;

    println!("Game exited. Syncing saves...");
    sync(&mut session, &game, SyncOptions::default()).await?;
    Ok(())
}

async fn region() -> Result<catalog::Region> {
    let http = gog_core::http_client();
    let token = match Session::load().await? {
        Some(mut s) => Some(s.access_token().await?),
        None => None,
    };
    Ok(catalog::region(&http, token.as_deref()).await.unwrap_or_default())
}

async fn store_page(query: CatalogQuery, json: bool) -> Result<()> {
    let region = region().await?;
    let page = catalog::catalog(&gog_core::http_client(), &region, &query).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&page)?);
        return Ok(());
    }
    for p in &page.products {
        let price = match (&p.price, p.coming_soon) {
            (_, true) => "soon".to_owned(),
            (Some(pr), _) if pr.free => "free".to_owned(),
            (Some(pr), _) => format!("{} {}", pr.final_price, pr.discount.as_deref().unwrap_or("")),
            (None, _) => "-".to_owned(),
        };
        println!("{:>12}  {:<14}  {}", p.id, price.trim_end(), p.title);
    }
    println!("
page {} of {} ({} products, {})", query.page, page.pages, page.total, region.country);
    Ok(())
}

async fn product(id: u64, json: bool) -> Result<()> {
    let p = catalog::product(&gog_core::http_client(), id).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&p)?);
        return Ok(());
    }
    println!("{} ({})", p.title, p.id);
    println!("  released:   {}", p.release_date.as_deref().unwrap_or("?"));
    println!("  developer:  {}", p.developers.join(", "));
    println!("  publisher:  {}", p.publisher.as_deref().unwrap_or("?"));
    println!("  for sale:   {}", p.available_for_sale);
    println!("  tags:       {}", p.tags.join(", "));
    println!("  features:   {}", p.features.join(", "));
    println!("  systems:    {}", p.systems.iter().map(|s| s.os.as_str()).collect::<Vec<_>>().join(", "));
    println!("  languages:  {}", p.languages.len());
    println!("  media:      {} screenshots, {} videos", p.screenshots.len(), p.videos.len());
    println!("  store:      {}", p.store_link.as_deref().unwrap_or("?"));
    Ok(())
}
