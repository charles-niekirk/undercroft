//! The `undercroft` binary: the API server and the bulk dataset loaders.

mod db;
mod ingest;
mod keys;
mod server;

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use undercroft_api::Config;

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
        #[arg(long, env = "UNDERCROFT_LISTEN", default_value = "0.0.0.0:8080")]
        listen: SocketAddr,
    },
    /// Apply pending database migrations.
    Migrate {
        /// Postgres connection URL.
        #[arg(long, env = "UNDERCROFT_DATABASE_URL", hide_env_values = true)]
        database_url: String,
    },
    /// Download a bulk open dataset's current release and load it into PostGIS.
    ///
    /// Needs a migrated database (`migrate`). The release is downloaded into the
    /// data directory, verified, copied into a staging table and swapped in
    /// atomically. A release that is already loaded is skipped.
    Ingest {
        /// The dataset to load.
        #[arg(value_parser = ingest::dataset_names())]
        dataset: String,
        /// Postgres connection URL.
        #[arg(long, env = "UNDERCROFT_DATABASE_URL", hide_env_values = true)]
        database_url: String,
        /// Where downloads go (one directory per dataset). The latest is kept
        /// so a rerun can skip the download; older ones are deleted after a
        /// successful load.
        #[arg(long, env = "UNDERCROFT_DATA_DIR", default_value = "data")]
        data_dir: PathBuf,
        /// Load the release even if it is already loaded, older than the live
        /// one, or much smaller than it.
        #[arg(long)]
        force: bool,
    },
    /// Manage client API keys. Needs a migrated database (`migrate`).
    Keys {
        #[command(subcommand)]
        command: keys::KeysCommand,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let command = Cli::parse().command;
    let config = Config::from_env()?;
    let telemetry = undercroft_api::init_telemetry(&config);

    let result = match command {
        Command::Serve { listen } => server::serve(listen, config).await,
        Command::Migrate { database_url } => db::migrate(&database_url).await,
        Command::Ingest {
            dataset,
            database_url,
            data_dir,
            force,
        } => ingest::run(&dataset, &database_url, data_dir, force).await,
        Command::Keys { command } => keys::run(command).await,
    };
    // Flushes queued spans, for a couple of seconds at most; blocking, so off
    // the async threads.
    if telemetry.is_exporting() {
        let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::Cli;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn ingest_accepts_only_known_datasets() {
        let parse = |dataset: &str| {
            Cli::try_parse_from([
                "undercroft",
                "ingest",
                dataset,
                "--database-url",
                "postgres://x",
            ])
        };

        for known in ["os-open-uprn", "onsud"] {
            assert!(parse(known).is_ok(), "{known}");
        }
        let error = parse("os-open-uprns").unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidValue);
    }

    #[test]
    fn keys_subcommands_parse() {
        let parse = |args: &[&str]| {
            let mut argv = vec!["undercroft", "keys"];
            argv.extend_from_slice(args);
            argv.extend(["--database-url", "postgres://x"]);
            Cli::try_parse_from(argv)
        };

        assert!(parse(&["create", "--name", "test client"]).is_ok());
        assert!(parse(&["create", "--name", "x", "--rate-per-minute", "120"]).is_ok());
        assert!(parse(&["create", "--name", "x", "--rate-per-minute", "0"]).is_err());
        assert!(parse(&["list"]).is_ok());
        assert!(parse(&["revoke", "0123456789ab"]).is_ok());
        assert!(parse(&["create"]).is_err(), "a name is required");
        assert!(parse(&["revoke"]).is_err(), "a public id is required");
    }
}
