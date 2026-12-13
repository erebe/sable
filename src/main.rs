mod changes;
mod cli;
mod command;
mod store;
mod utils;

use clap::Parser;

fn main() {
    if let Err(error) = command::run(cli::Cli::parse()) {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    }
}
