//! RustPilot command-line interface.
//!
//! Phase 0 ships only `rustpilot doctor`; `run` arrives in Phase 1 and `serve` in Phase 2.

mod doctor;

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
    /// Check that this machine can run RustPilot (browser, writable folders, credentials).
    Doctor(doctor::DoctorArgs),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Doctor(args) => doctor::run(&args),
    }
}
