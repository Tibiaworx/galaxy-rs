use std::io::{self, BufRead, Write};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use gog_core::{auth, store, AuthClient, Session};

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
    }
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
    let mut session = Session::load()
        .await?
        .ok_or(gog_core::Error::NotLoggedIn)
        .context("run `galaxy-rs login` first")?;
    let games = session.library().await?;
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
