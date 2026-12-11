//! `anthroxy claude`: Claude Code started with the variables `env` prints,
//! and the model windows as `--settings`, once the router answers.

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
    // The launcher of the session this runs in, if any: inherited, it makes
    // claude wait for that launcher to sign it in, and it says "Not logged in".
    command.env_remove("CLAUDE_CODE_ENTRYPOINT");
    let (env, address, through) = if args.intercept {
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
        let through = format!(
            "the intercepting listener at {proxy}: the subscription stays, [[models]] models take their route"
        );
        (env, proxy, through)
    } else {
        let host = client_env::host(&config, args.host.as_deref());
        let base = client_env::base_url(&config, &host);
        let env = ClientEnv::gateway(&config, &base)?;
        let through = format!("the router at {base}");
        (env, base, through)
    };
    command.envs(env.vars().iter().cloned());
    // Before the user's arguments, so that a `--` among them cannot turn the
    // option into a prompt.
    match env.settings_argument() {
        Some(_) if names_settings(&args.args) => {
            eprintln!(
                "anthroxy: your --settings is kept as given; the model windows are not passed"
            );
        }
        Some(settings) => {
            command.arg("--settings").arg(settings);
        }
        None => {}
    }
    command.args(&args.args);
    answering(address.strip_prefix("http://").unwrap_or(&address))?;
    eprintln!("anthroxy: starting claude through {through}");
    launch(command)
}

/// Whether `args` already carry `--settings`, spelled `--settings X` or
/// `--settings=X`.
fn names_settings(args: &[OsString]) -> bool {
    args.iter().any(|arg| {
        let arg = arg.as_encoded_bytes();
        arg == b"--settings" || arg.starts_with(b"--settings=")
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_settings_option_among_the_arguments_is_found_in_both_spellings() {
        assert!(names_settings(&args(&[
            "-p",
            "hi",
            "--settings",
            "mine.json"
        ])));
        assert!(names_settings(&args(&["--settings={}"])));
        assert!(!names_settings(&args(&["--settings-x", "a"])));
        assert!(!names_settings(&args(&["-p", "use --settings here"])));
        assert!(!names_settings(&args(&[])));
    }
}
