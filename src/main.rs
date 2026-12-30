mod changes;
mod cli;
mod command;
mod store;
mod utils;

fn main() {
    if let Err(error) = run() {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    // No thread may exist yet: assuming a user changes the environment.
    let cli = cli::Cli::parse_as_user(utils::account::assume)?;
    command::run(cli)
}
