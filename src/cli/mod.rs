//! Command-line interface. Every subcommand is a small module; this file only
//! declares the grammar and dispatches.

mod check;
mod claude;
mod credential;
mod env;
mod init;
mod intercept;
mod models;
mod serve;
mod service;
mod style;

use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};

use crate::config::{self, Config, ConfigError, LogFormat};

pub use style::Style;

/// clap's default template omits the author; this one prints it under the
/// version line of `--help` only.
const HELP_TEMPLATE: &str = "\
{name} {version}
{author-with-newline}{about-with-newline}
{usage-heading} {usage}

{all-args}{after-help}";

const AFTER_HELP: &str = "\
Getting started:
  1. anthroxy init            write a commented config with a fresh token
  2. edit backends and models in the file it printed
  3. anthroxy check           validate and probe every backend
  4. anthroxy serve           start the router
  5. anthroxy env             copy the variables into Claude Code's shell

Then pick any configured model with /model inside Claude Code.";

#[derive(Debug, Clone, Parser)]
#[command(
    name = "anthroxy",
    version = crate::build_info::VERSION,
    author,
    about = "One endpoint for Claude Code in front of several Anthropic-compatible backends",
    after_help = AFTER_HELP,
    help_template = HELP_TEMPLATE,
    propagate_version = true
)]
pub struct Cli {
    /// Configuration file [default: ~/.config/anthroxy/config.toml]
    #[arg(short, long, global = true, env = config::CONFIG_ENV, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Log filter: error|warn|info|debug|trace, or a directive such as
    /// "anthroxy=debug,info". Overrides RUST_LOG and the file.
    #[arg(short = 'l', long, global = true, value_name = "FILTER")]
    pub log_level: Option<String>,

    /// Log line format; overrides the file
    #[arg(long, global = true, value_enum, value_name = "FORMAT")]
    pub log_format: Option<LogFormat>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Start the router. SIGHUP (or `anthroxy service reload`) re-reads
    /// the configuration without dropping connections.
    Serve(serve::ServeArgs),
    /// Validate the configuration and probe every backend
    Check(check::CheckArgs),
    /// Run each backend's credential command and report what it produced
    Credential(credential::CredentialArgs),
    /// Show the models Claude Code will see and where each one goes
    Models,
    /// Write a commented example configuration with a fresh token
    Init(init::InitArgs),
    /// Print the environment variables that point Claude Code at the router
    Env(env::EnvArgs),
    /// Install, remove or inspect the systemd user service (Linux)
    Service(service::ServiceArgs),
    /// Manage the intercepting listener: its CA and its kill switch
    Intercept(intercept::InterceptArgs),
    /// Start Claude Code pointed at the router, with the variables `env`
    /// prints; `--intercept` for the intercepting listener
    Claude(claude::ClaudeArgs),
}

impl Cli {
    /// Explicit `--config`, else `$ANTHROXY_CONFIG`, else the default.
    pub fn config_path(&self) -> PathBuf {
        self.config.clone().unwrap_or_else(config::default_path)
    }

    /// The file is named once: a problem with its contents does not say which
    /// file it was, a problem reading it already does.
    fn load_config(&self) -> anyhow::Result<Config> {
        let path = self.config_path();
        Config::load(&path).map_err(|error| match &error {
            ConfigError::Read { .. } => anyhow::anyhow!("{error}"),
            _ => anyhow::anyhow!("{error}\n  (file: {})", path.display()),
        })
    }

    /// The filter and format this run installs. `fallback` applies when
    /// neither the command line, `RUST_LOG` nor the file says otherwise.
    fn logging(&self, config: Option<&Config>, fallback: &str) -> (String, LogFormat) {
        let from_file = config.map(|c| c.logging.level.as_str()).unwrap_or(fallback);
        let directives = crate::observability::resolve_directives(
            self.log_level.as_deref(),
            std::env::var("RUST_LOG").ok().as_deref(),
            from_file,
        );
        let format = self
            .log_format
            .or(config.map(|c| c.logging.format))
            .unwrap_or_default();
        (directives, format)
    }

    /// Installs the tracing subscriber, once per process.
    fn init_tracing(&self, config: Option<&Config>, fallback: &str) -> anyhow::Result<()> {
        let (directives, format) = self.logging(config, fallback);
        crate::observability::init(&directives, format)
            .map_err(|e| anyhow::anyhow!("invalid log filter `{directives}`: {e}"))
    }
}

/// Runs the parsed command line. Errors are already user-facing text.
pub fn run(cli: Cli) -> anyhow::Result<()> {
    let style = Style::detect();
    match &cli.command {
        Command::Serve(args) => block_on(serve::run(&cli, args, &style)),
        Command::Check(args) => block_on(check::run(&cli, args, &style)),
        Command::Credential(args) => block_on(credential::run(&cli, args, &style)),
        Command::Models => models::run(&cli, &style),
        Command::Init(args) => init::run(&cli, args, &style),
        Command::Env(args) => env::run(&cli, args),
        Command::Service(args) => block_on(service::run(&cli, args, &style)),
        Command::Intercept(args) => intercept::run(&cli, args, &style),
        Command::Claude(args) => claude::run(&cli, args),
    }
}

fn block_on<F: std::future::Future<Output = anyhow::Result<()>>>(future: F) -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(future)
}

/// `~` shown instead of the home directory, for compact output.
pub fn display_path(path: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

fn is_wsl() -> bool {
    std::fs::read_to_string("/proc/version")
        .map(|v| v.to_ascii_lowercase().contains("microsoft"))
        .unwrap_or(false)
}
