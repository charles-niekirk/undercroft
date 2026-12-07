//! The `undercroft` binary: the API server and the bulk dataset loaders.

mod server;

use std::net::SocketAddr;

use anyhow::bail;
use clap::{Parser, Subcommand};

/// Undercroft: UK property intelligence from open government data.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP API server.
    Serve {
        /// Address to listen on.
        #[arg(long, default_value = "0.0.0.0:8080")]
        listen: SocketAddr,
    },
    /// Load a bulk open dataset into PostGIS.
    Ingest {
        /// Name of the dataset to load, e.g. `os-open-uprn`.
        dataset: String,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().init();

    match Cli::parse().command {
        Command::Serve { listen } => server::serve(listen).await,
        Command::Ingest { dataset } => {
            bail!("ingest is not implemented yet (dataset `{dataset}`); see roadmap PR 3.1")
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::Cli;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
