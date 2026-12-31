mod agent;
mod api;
mod app;
pub mod background;
mod cli;
mod clipboard;
mod commands;
mod history;
mod images;
mod journal;
mod message;
mod session;
mod skills;
mod text;
mod tools;
mod tui;
mod workspace;

use anyhow::Result;
use clap::Parser;
use cli::{Cli, Command};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let result = match cli.command.unwrap_or(Command::Chat) {
        Command::Chat => commands::chat::run(cli.directory),
        Command::Exec { prompt, effort } => commands::exec::run(cli.directory, prompt, effort),
    };
    background::shutdown();
    result
}
