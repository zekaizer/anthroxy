use clap::{Args, Subcommand};

use super::{Cli, Style, display_path};
use crate::config::InterceptConfig;
use crate::intercept::{ca, desktop, switch};

#[derive(Debug, Clone, Args)]
pub struct InterceptArgs {
    #[command(subcommand)]
    pub action: Action,
}

#[derive(Debug, Clone, Subcommand)]
pub enum Action {
    /// Create the CA that signs intercepted hosts' certificates
    Init,
    /// Terminate the intercepted hosts again (removes the tunnel file)
    On,
    /// Tunnel every host untouched, without a restart (the kill switch)
    Off,
    /// Show the listener, the CA and the switch
    Status,
    /// Print the PowerShell script that sets up the Claude desktop app on
    /// Windows, and takes that back with -Undo
    DesktopScript {
        /// Host name or address the Windows machine reaches the listener at
        /// [default: derived from intercept.listen; "localhost" when it binds every interface]
        #[arg(long, value_name = "HOST")]
        host: Option<String>,
    },
}

pub fn run(cli: &Cli, args: &InterceptArgs, style: &Style) -> anyhow::Result<()> {
    let config = cli.load_config()?;
    let Some(intercept) = &config.intercept else {
        anyhow::bail!(
            "the configuration has no [intercept] table; add one to {}",
            display_path(&cli.config_path())
        );
    };
    let dir = &intercept.ca_dir;
    match &args.action {
        Action::Init => {
            let cert = ca::init(dir)?;
            println!(
                "{} created a CA in {}",
                style.ok_mark(),
                style.bold(&display_path(dir))
            );
            println!();
            println!(
                "Clients trust it through NODE_EXTRA_CA_CERTS={}",
                cert.display()
            );
            println!("  anthroxy env --intercept             the settings for Claude Code");
            println!("  anthroxy intercept desktop-script    the desktop app on Windows");
            println!("The key never leaves {}.", display_path(dir));
        }
        Action::On | Action::Off => {
            let on = matches!(args.action, Action::On);
            switch::set(dir, on).map_err(|e| anyhow::anyhow!("{}: {e}", display_path(dir)))?;
            println!("{} interception {}", style.ok_mark(), state(on));
        }
        Action::Status => status(intercept, style),
        Action::DesktopScript { host } => {
            let authority = ca::Authority::load(dir)?;
            print!(
                "{}",
                desktop::script(
                    &config,
                    intercept.listen,
                    host.as_deref(),
                    authority.certificate()
                )
            );
        }
    }
    Ok(())
}

fn state(on: bool) -> &'static str {
    match on {
        true => "on",
        false => "off: every host is tunnelled",
    }
}

fn status(intercept: &InterceptConfig, style: &Style) {
    let dir = &intercept.ca_dir;
    println!("listen        {}", intercept.listen);
    println!(
        "CA            {}",
        match ca::Authority::load(dir) {
            Ok(_) => display_path(&dir.join(ca::CERT_FILE)),
            Err(error) => style.warn(&error.to_string()),
        }
    );
    println!("interception  {}", state(switch::is_on(dir)));
}
