use std::io::{self, IsTerminal};

use anyhow::{bail, Result};

mod agent;
mod auth;
mod cli_args;
mod commands;
mod config;
mod model;
mod permission;
mod policy;
mod promotion;
mod runtime;
mod session;
mod storage;
mod ui;
mod util;
#[cfg(target_os = "linux")]
mod worker_capsule;

use auth::openai::run_auth;
use cli_args::{parse_cli, print_cli_help, Command, TuiView};
use commands::agent::{run_agent, run_agents};
use commands::agent_ask::top_level_ask;
use commands::config::run_config;
use commands::doctor::run_doctor;
use commands::mcp::run_mcp;
use commands::session::run_session;
use commands::top_level::{
    run_accept, run_add, run_clear, run_index, run_ingest, run_list, run_open, run_reject,
    run_review, run_rm, run_scan, run_search, run_show, run_switch,
};
use ui::{run_plain_ui_mode_with_initial_tab, run_top_level_ui_mode};

pub(crate) const DEFAULT_AGENT_MAX_TOOL_ROUNDS: usize = 128;
const BACKGROUND_RUN_UNRESPONSIVE_SECONDS: i64 = 30 * 60;
pub(crate) const FOLDER_SESSION_COMPACT_SNIPPET_CHARS: usize = 1_200;
pub(crate) const FOLDER_SESSION_COMPACT_START_MARKER: &str = "<!-- djinn:generated:start -->";
pub(crate) const FOLDER_SESSION_COMPACT_END_MARKER: &str = "<!-- djinn:generated:end -->";

fn main() -> Result<()> {
    let cli = parse_cli();
    if cli.ui {
        if cli.command.is_some() {
            bail!("-b/--ui opens the Djinn UI and cannot be combined with a Djinn subcommand");
        }
        return match cli.session {
            Some(session) => run_top_level_ui_mode(Some(session)),
            None => run_plain_ui_mode_with_initial_tab("sessions"),
        };
    }
    if let Some(session) = cli.session {
        if cli.command.is_some() {
            bail!("-s/--session opens a focused Djinn UI session and cannot be combined with a Djinn subcommand unless -b/--ui is also set");
        }
        return run_top_level_ui_mode(Some(session));
    }
    let Some(command) = cli.command else {
        if io::stdin().is_terminal() && io::stdout().is_terminal() {
            return run_plain_ui_mode_with_initial_tab("sessions");
        }
        print_cli_help()?;
        return Ok(());
    };
    match command {
        #[cfg(target_os = "linux")]
        Command::Worker(args) => std::process::exit(worker_capsule::run(args)),
        Command::Execute(args) => commands::execute::run_execute(args),
        Command::List(args) => run_list(args),
        Command::Show(args) => run_show(args),
        Command::Add(args) => run_add(args),
        Command::Accept(args) => run_accept(args),
        Command::Reject(args) => run_reject(args),
        Command::Ingest(args) => run_ingest(args),
        Command::Review(args) => run_review(args),
        Command::Rm(args) => run_rm(args),
        Command::Clear(args) => run_clear(args),
        Command::Scan(args) => run_scan(args),
        Command::Index(args) => run_index(args),
        Command::Search(args) => run_search(args),
        Command::Switch(args) => run_switch(args),
        Command::Open(args) => run_open(args),
        Command::Config(args) => run_config(args),
        Command::Doctor(args) => run_doctor(args),
        Command::Auth(args) => run_auth(args),
        Command::Mcp(args) => run_mcp(args),
        Command::Ask(args) => top_level_ask(args),
        Command::Session(args) => run_session(args),
        Command::Agent(args) => run_agent(args),
        Command::Agents(args) => run_agents(args),
        Command::Tui(args) => run_plain_ui_mode_with_initial_tab(tui_initial_tab(args.view)),
    }
}

fn tui_initial_tab(view: TuiView) -> &'static str {
    match view {
        TuiView::Tools => "tools",
        TuiView::Sessions => "sessions",
        TuiView::Memories => "memories",
        TuiView::Suggestions => "suggestions",
        TuiView::Skills => "skills",
    }
}
