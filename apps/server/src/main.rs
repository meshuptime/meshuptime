//! `meshuptime`: the single application binary (spec §24).

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use meshuptime_config::{Config, LogFormat};
use meshuptime_observability::{Metrics, TracingFormat, init_tracing};
use meshuptime_server::{orchestration, tokens_cli, users_cli, wiring};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "meshuptime", version, about = "Mesh-native uptime monitoring")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the revision compiled into this binary, without starting a node.
    BuildRevision {
        /// Fail if the binary was built from a different revision.
        #[arg(long, env = "MESHUPTIME_GIT_SHA")]
        expect: Option<String>,
    },
    /// Run the server (API, mesh runtime, background tasks) until SIGTERM or SIGINT.
    Serve {
        /// TOML configuration file; `MESHUPTIME__*` environment variables override it.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Create a mesh on this node first, unless it already belongs to one.
        #[arg(long, conflicts_with = "join")]
        init: bool,
        /// Join a mesh with this enrollment package first, unless already a member.
        #[arg(long)]
        join: Option<PathBuf>,
    },
    /// Create a mesh with this node as its first member and certificate authority.
    Init {
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Enroll this node with a package from an existing member, then start it with `serve`.
    Join {
        /// The enrollment package file (`meshuptime node enroll` writes it).
        #[arg(long)]
        package: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Admit or revoke nodes (needs this node's `serve` running).
    Node {
        #[command(subcommand)]
        command: NodeCommand,
    },
    /// Copy the certificate authority to another full node.
    Authority {
        #[command(subcommand)]
        command: AuthorityCommand,
    },
    /// Print the OpenAPI document (deterministic; used for the committed contract).
    Openapi {
        /// Write to this file instead of stdout.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Manage users from this node's shell (no bootstrap token or browser needed).
    Users {
        #[command(subcommand)]
        command: UsersCommand,
    },
    /// Create cluster API tokens (no owning user), and list and revoke API tokens of any kind,
    /// from this node's shell.
    Tokens {
        #[command(subcommand)]
        command: TokensCommand,
    },
    /// Exit 0 when the URL answers HTTP 200 (container HEALTHCHECK without curl).
    Healthcheck {
        #[arg(long, default_value = "http://127.0.0.1:8080/livez")]
        url: String,
        #[arg(long, default_value_t = 2000)]
        timeout_ms: u64,
    },
}

#[derive(Subcommand)]
enum NodeCommand {
    /// Write a one-time enrollment package for a new node.
    Enroll {
        /// The new node's name.
        #[arg(long)]
        name: String,
        /// full (a database replica), api or worker.
        #[arg(long, default_value = "full")]
        role: String,
        /// How long the package works, in minutes (1–10080).
        #[arg(long, default_value_t = 60)]
        ttl_minutes: u64,
        /// Re-enroll an existing node identity (after its certificate expired).
        #[arg(long)]
        node_id: Option<String>,
        /// Where to write the package (mode 0600).
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Revoke a node permanently.
    Revoke {
        node_id: String,
        #[arg(long, default_value = "")]
        reason: String,
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum AuthorityCommand {
    /// Write this node's authority (the CA key) to a file, mode 0600.
    Export {
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Create a new mesh's authority offline (a cluster id and CA), as a bundle, mode 0600.
    Create {
        #[arg(long)]
        out: PathBuf,
    },
    /// Make this node an authority too, from an exported bundle.
    Import {
        #[arg(long)]
        bundle: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum UsersCommand {
    /// Create an administrator and print a one-time enrollment token for their first passkey.
    CreateAdmin {
        #[arg(long)]
        username: String,
        #[arg(long)]
        display_name: Option<String>,
        /// TOML configuration file; `MESHUPTIME__*` environment variables override it.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print a new one-time enrollment token for an existing user (a lost passkey, or another
    /// device); earlier unused tokens stop working.
    Enroll {
        #[arg(long)]
        username: String,
        /// TOML configuration file; `MESHUPTIME__*` environment variables override it.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Command::BuildRevision { expect } => {
            let actual = wiring::git_sha();
            if let Some(expected) = expect
                && expected != actual
            {
                bail!("binary revision {actual} does not match expected revision {expected}");
            }
            println!("{actual}");
            Ok(ExitCode::SUCCESS)
        }
        Command::Serve { config, init, join } => {
            let loaded = load_config(config.as_deref())?;
            let auto_join = loaded
                .orchestration
                .as_ref()
                .is_some_and(|o| o.auto_join.is_some());
            if auto_join && (init || join.is_some()) {
                bail!(
                    "--init and --join cannot be combined with orchestration.auto_join, which decides whether to initialize or join"
                );
            }
            let _tracing = init_logging(&loaded)?;
            if init || join.is_some() {
                let message = block_on(async {
                    match &join {
                        Some(path) => {
                            let package = meshuptime_orchestrator::package::Package::read(path)?;
                            orchestration::join(&loaded, &package).await
                        }
                        None => orchestration::init(&loaded).await,
                    }
                })?;
                eprintln!("{message}");
            }
            if auto_join {
                let message = block_on(orchestration::auto_join(&loaded))?;
                tracing::info!("{message}");
            }
            if let Some(message) = orchestration::ensure_authority(&loaded)? {
                eprintln!("{message}");
            }
            serve(loaded)
        }
        Command::Init { config } => {
            let config = load_config(config.as_deref())?;
            println!("{}", block_on(orchestration::init(&config))?);
            Ok(ExitCode::SUCCESS)
        }
        Command::Join { package, config } => {
            let config = load_config(config.as_deref())?;
            let package = meshuptime_orchestrator::package::Package::read(&package)?;
            println!("{}", block_on(orchestration::join(&config, &package))?);
            Ok(ExitCode::SUCCESS)
        }
        Command::Node { command } => node(command),
        Command::Authority { command } => authority(command),
        Command::Openapi { output } => {
            let json = meshuptime_api::openapi_json();
            match output {
                Some(path) => std::fs::write(&path, json)
                    .with_context(|| format!("writing {}", path.display()))?,
                None => std::io::stdout().lock().write_all(json.as_bytes())?,
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Users { command } => users(command),
        Command::Tokens { command } => tokens(command),
        Command::Healthcheck { url, timeout_ms } => {
            healthcheck(&url, Duration::from_millis(timeout_ms))
        }
    }
}

fn healthcheck(url: &str, timeout: Duration) -> Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .no_proxy()
            .build()?;
        let response = client
            .get(url)
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        if response.status() != reqwest::StatusCode::OK {
            bail!("GET {url} returned {}", response.status());
        }
        Ok(ExitCode::SUCCESS)
    })
}

fn block_on<T>(future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(future)
}

fn parse_node_id(s: &str) -> Result<meshuptime_domain::ids::NodeId> {
    s.parse()
        .map_err(|_| anyhow::anyhow!("{s:?} is not a node id (a UUID)"))
}

fn node(command: NodeCommand) -> Result<ExitCode> {
    match command {
        NodeCommand::Enroll {
            name,
            role,
            ttl_minutes,
            node_id,
            out,
            config,
        } => {
            let config = load_config(config.as_deref())?;
            let role = meshuptime_orchestrator::MemberRole::parse(&role)
                .ok_or_else(|| anyhow::anyhow!("--role must be full, api or worker"))?;
            let node_id = node_id.as_deref().map(parse_node_id).transpose()?;
            let message = block_on(orchestration::enroll(
                &config,
                &name,
                role,
                Duration::from_secs(ttl_minutes.saturating_mul(60)),
                node_id,
                &out,
            ))?;
            println!("{message}");
        }
        NodeCommand::Revoke {
            node_id,
            reason,
            config,
        } => {
            let config = load_config(config.as_deref())?;
            let node = parse_node_id(&node_id)?;
            println!(
                "{}",
                block_on(orchestration::revoke_node(&config, node, &reason))?
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn authority(command: AuthorityCommand) -> Result<ExitCode> {
    match command {
        AuthorityCommand::Create { out } => {
            println!("{}", orchestration::authority_create(&out)?);
        }
        AuthorityCommand::Export { out, config } => {
            let config = load_config(config.as_deref())?;
            println!("{}", orchestration::authority_export(&config, &out)?);
        }
        AuthorityCommand::Import { bundle, config } => {
            let config = load_config(config.as_deref())?;
            println!("{}", orchestration::authority_import(&config, &bundle)?);
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Subcommand)]
enum TokensCommand {
    /// Create a cluster token. The secret is printed on stdout alone (the id goes to stderr).
    Create {
        #[arg(long)]
        name: String,
        /// A scope such as `monitors:write`; repeat for several.
        #[arg(long = "scope", required = true)]
        scopes: Vec<String>,
        /// Days until the token expires (1 to 3650); omit for a token that never expires.
        #[arg(long)]
        expires_in_days: Option<u32>,
        /// TOML configuration file; `MESHUPTIME__*` environment variables override it.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// List API tokens: id, kind, name, scopes and expiry.
    List {
        /// Only this kind of token.
        #[arg(long, value_parser = ["personal", "cluster", "bootstrap"])]
        kind: Option<String>,
        /// TOML configuration file; `MESHUPTIME__*` environment variables override it.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Revoke a personal, cluster or bootstrap token by id.
    Revoke {
        id: String,
        /// TOML configuration file; `MESHUPTIME__*` environment variables override it.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

fn load_config(path: Option<&Path>) -> Result<Config> {
    let env: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    Ok(Config::load(path, &env)?)
}

/// Prints the token on stdout only; nothing is logged.
fn users(command: UsersCommand) -> Result<ExitCode> {
    use secrecy::ExposeSecret;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let issued = runtime.block_on(async {
        match command {
            UsersCommand::CreateAdmin {
                username,
                display_name,
                config,
            } => {
                let config = load_config(config.as_deref())?;
                users_cli::create_admin(&config, &username, display_name).await
            }
            UsersCommand::Enroll { username, config } => {
                let config = load_config(config.as_deref())?;
                users_cli::enroll(&config, &username).await
            }
        }
    })?;
    let mut out = std::io::stdout().lock();
    writeln!(out, "enrollment token: {}", issued.token.expose_secret())?;
    writeln!(out, "expires: {}", issued.expires_at.to_rfc3339())?;
    eprintln!(
        "Open the enrollment page with this token (or POST it to /api/v1/auth/enrollment/start) to register a passkey."
    );
    Ok(ExitCode::SUCCESS)
}

/// `create` prints the secret on stdout alone; ids and tables never mix with it.
fn tokens(command: TokensCommand) -> Result<ExitCode> {
    use secrecy::ExposeSecret;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        match command {
            TokensCommand::Create {
                name,
                scopes,
                expires_in_days,
                config,
            } => {
                let config = load_config(config.as_deref())?;
                let (view, secret) =
                    tokens_cli::create(&config, name, &scopes, expires_in_days).await?;
                let mut out = std::io::stdout().lock();
                writeln!(out, "{}", secret.expose_secret())?;
                eprintln!("id: {}", view.id);
                eprintln!(
                    "Shown once; store it now. Revoke with `meshuptime tokens revoke {}`.",
                    view.id
                );
            }
            TokensCommand::List { kind, config } => {
                let config = load_config(config.as_deref())?;
                let table = tokens_cli::list(&config, kind.as_deref()).await?;
                write!(std::io::stdout().lock(), "{table}")?;
            }
            TokensCommand::Revoke { id, config } => {
                let config = load_config(config.as_deref())?;
                tokens_cli::revoke(&config, &id).await?;
                eprintln!("revoked {id}");
            }
        }
        anyhow::Ok(())
    })?;
    Ok(ExitCode::SUCCESS)
}

fn serve(config: Config) -> Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        // Signal handlers first, so a signal during startup still shuts down cleanly.
        let shutdown = CancellationToken::new();
        install_signal_handlers(&shutdown)?;
        let metrics = Metrics::install()?;
        let running = wiring::start(config, Some(metrics), shutdown).await?;
        running.wait().await?;
        Ok(ExitCode::SUCCESS)
    })
}

/// Installs the configured log format and filter (idempotent: the first call wins).
fn init_logging(config: &Config) -> Result<meshuptime_observability::TracingGuard> {
    let format = match config.log.format {
        LogFormat::Json => TracingFormat::Json,
        LogFormat::Pretty => TracingFormat::Pretty,
    };
    Ok(init_tracing(format, &config.log.filter)?)
}

fn install_signal_handlers(shutdown: &CancellationToken) -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate =
        signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
    let mut interrupt = signal(SignalKind::interrupt()).context("installing the SIGINT handler")?;
    let token = shutdown.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => tracing::info!("SIGTERM received"),
            _ = interrupt.recv() => tracing::info!("SIGINT received"),
        }
        token.cancel();
    });
    Ok(())
}
