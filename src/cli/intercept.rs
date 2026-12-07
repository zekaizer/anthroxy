use clap::{Args, Subcommand};

use super::{Cli, Style, display_path};
use crate::config::InterceptConfig;
use crate::intercept::{ca, switch};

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
    match args.action {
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
            println!("  anthroxy env --intercept    the settings for Claude Code");
            println!("The key never leaves {}.", display_path(dir));
        }
        Action::On | Action::Off => {
            let on = matches!(args.action, Action::On);
            switch::set(dir, on).map_err(|e| anyhow::anyhow!("{}: {e}", display_path(dir)))?;
            println!("{} interception {}", style.ok_mark(), state(on));
        }
        Action::Status => status(intercept, style),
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
    let has_ca = dir.join(ca::KEY_FILE).exists() && dir.join(ca::CERT_FILE).exists();
    println!("listen        {}", intercept.listen);
    println!(
        "CA            {}",
        match has_ca {
            true => display_path(&dir.join(ca::CERT_FILE)),
            false => style.warn("no CA; create one with `anthroxy intercept init`"),
        }
    );
    println!("interception  {}", state(switch::is_on(dir)));
}
