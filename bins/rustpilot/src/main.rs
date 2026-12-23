//! RustPilot command-line interface: `run`, `research`, `eval`, `serve`, `user`, `token`,
//! `secret`, `audit`, `memory`, `gc` and `doctor`.

mod admin;
mod console;
mod doctor;
mod eval;
mod housekeeping;
mod report;
mod research;
mod run;
mod serve;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "rustpilot", version, about = "Autonomous AI browser agent")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run one task in a fresh browser.
    Run(run::RunArgs),
    /// Research a question with several agents in parallel; prints a cited report.
    Research(research::ResearchArgs),
    /// Run a task suite and report the success rate.
    Eval(eval::EvalArgs),
    /// Serve the web UI and its API (http://127.0.0.1:7878).
    Serve(serve::ServeArgs),
    /// Check that this machine can run RustPilot (browser, writable folders, credentials).
    Doctor(doctor::DoctorArgs),
    /// List or delete the site hints learned from earlier runs.
    #[command(subcommand)]
    Memory(housekeeping::MemoryCommand),
    /// Delete screenshots older than the retention period from run traces.
    Gc(housekeeping::GcArgs),
    /// Accounts that can sign in to the server.
    #[command(subcommand)]
    User(admin::UserCommand),
    /// API tokens for scripts.
    #[command(subcommand)]
    Token(admin::TokenCommand),
    /// Secrets the agent can type without seeing them (`{{secret:NAME}}`).
    #[command(subcommand)]
    Secret(admin::SecretCommand),
    /// Check or export the audit log.
    #[command(subcommand)]
    Audit(admin::AuditCommand),
}

fn main() -> ExitCode {
    let mut filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    // The DevTools messages carry typed secrets and page contents.
    let log_cdp = std::env::var_os("RP_LOG_CDP").is_some_and(|v| v == "1");
    if !log_cdp {
        for d in rp_browser::QUIET_CDP_LOGS {
            if let Ok(d) = d.parse() {
                filter = filter.add_directive(d);
            }
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    if log_cdp {
        eprintln!(
            "warning: RP_LOG_CDP=1: DevTools messages are logged, including typed secrets and page contents"
        );
    }
    let cli = Cli::parse();
    let command = match cli.command {
        Command::Doctor(args) => return doctor::run(&args),
        Command::Memory(cmd) => return report(housekeeping::memory(&cmd)),
        Command::Gc(args) => return report(housekeeping::gc(&args)),
        Command::Secret(cmd) => return report(admin::secret(cmd)),
        other => other,
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async {
        match command {
            Command::Run(args) => run::run(args).await,
            Command::Research(args) => research::research(args).await,
            Command::Eval(args) => eval::eval(args).await,
            Command::Serve(args) => serve::serve(args).await,
            Command::User(cmd) => admin::user(cmd).await,
            Command::Token(cmd) => admin::token(cmd).await,
            Command::Audit(cmd) => admin::audit(cmd).await,
            Command::Doctor(_) | Command::Memory(_) | Command::Gc(_) | Command::Secret(_) => {
                Ok(true)
            }
        }
    });
    report(result)
}

fn report(result: anyhow::Result<bool>) -> ExitCode {
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
