//! `anthroxy claude`: Claude Code started with the variables `env` prints,
//! once the router answers.

use std::ffi::OsString;
use std::net::{TcpStream, ToSocketAddrs};
use std::process::Command;
use std::time::Duration;

use clap::Args;

use super::Cli;
use crate::config::client_env::{self, ClientEnv};
use crate::intercept::ca;

/// How long the router has to accept the check's connection.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Args)]
pub struct ClaudeArgs {
    /// Host name or address Claude Code reaches the router at [default: as `env`]
    #[arg(long, value_name = "HOST")]
    pub host: Option<String>,
    /// Through the intercepting listener: the subscription stays and only
    /// [[models]] models take their route
    #[arg(long, conflicts_with = "host")]
    pub intercept: bool,
    /// Passed to claude as they are, from the first one anthroxy does not know
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "CLAUDE ARGS"
    )]
    pub args: Vec<OsString>,
}

pub fn run(cli: &Cli, args: &ClaudeArgs) -> anyhow::Result<()> {
    let config = cli.load_config()?;
    let mut command = Command::new("claude");
    command.args(&args.args);
    // The launcher of the session this runs in, if any: inherited, it makes
    // claude wait for that launcher to sign it in, and it says "Not logged in".
    command.env_remove("CLAUDE_CODE_ENTRYPOINT");
    let (address, through) = if args.intercept {
        let intercept = config.intercept.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "the configuration has no [intercept] table; add one (the console's Intercept tab shows how), or start without --intercept"
            )
        })?;
        if !intercept.ca_dir.join(ca::CERT_FILE).exists() {
            anyhow::bail!(
                "no intercept CA in {}; create one with `anthroxy intercept init`",
                intercept.ca_dir.display()
            );
        }
        let env = ClientEnv::intercept(&config).expect("the configuration has [intercept]");
        let proxy = env.vars()[0].1.clone();
        // Left in the environment, they would send every request through the
        // gateway, off the subscription.
        for name in client_env::GATEWAY_NAMES {
            command.env_remove(name);
        }
        command.envs(env.vars().iter().cloned());
        let through = format!(
            "the intercepting listener at {proxy}: the subscription stays, [[models]] models take their route"
        );
        (proxy, through)
    } else {
        let host = client_env::host(&config, args.host.as_deref());
        let base = client_env::base_url(&config, &host);
        command.envs(ClientEnv::gateway(&config, &base)?.vars().iter().cloned());
        let through = format!("the router at {base}");
        (base, through)
    };
    answering(address.strip_prefix("http://").unwrap_or(&address))?;
    eprintln!("anthroxy: starting claude through {through}");
    launch(command)
}

/// Fails unless something accepts a connection at `target` (`host:port`).
fn answering(target: &str) -> anyhow::Result<()> {
    let accepted = target.to_socket_addrs().is_ok_and(|mut addresses| {
        addresses.any(|address| TcpStream::connect_timeout(&address, ANSWER_TIMEOUT).is_ok())
    });
    if accepted {
        return Ok(());
    }
    anyhow::bail!(
        "anthroxy is not answering on {target}; start it first (`anthroxy serve`, or `anthroxy service install` to keep it running). Claude Code was not started."
    )
}

/// Becomes claude: its terminal, signals and exit status are claude's own.
#[cfg(unix)]
fn launch(mut command: Command) -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    Err(not_started(command.exec()))
}

#[cfg(not(unix))]
fn launch(mut command: Command) -> anyhow::Result<()> {
    let status = command.status().map_err(not_started)?;
    std::process::exit(status.code().unwrap_or(1));
}

fn not_started(error: std::io::Error) -> anyhow::Error {
    match error.kind() {
        std::io::ErrorKind::NotFound => {
            anyhow::anyhow!(
                "`claude` is not on PATH; install Claude Code, or add its directory to PATH"
            )
        }
        _ => anyhow::anyhow!("cannot start claude: {error}"),
    }
}
