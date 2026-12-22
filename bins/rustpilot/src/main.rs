//! RustPilot command-line interface: `run`, `eval`, `serve`, `memory`, `gc` and `doctor`.

mod console;
mod doctor;
mod eval;
mod housekeeping;
mod report;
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
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let command = match cli.command {
        Command::Doctor(args) => return doctor::run(&args),
        Command::Memory(cmd) => return report(housekeeping::memory(&cmd)),
        Command::Gc(args) => return report(housekeeping::gc(&args)),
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
            Command::Eval(args) => eval::eval(args).await,
            Command::Serve(args) => serve::serve(args).await,
            Command::Doctor(_) | Command::Memory(_) | Command::Gc(_) => Ok(true),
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
