use clap::Args;

use super::{Cli, is_wsl};
use crate::config::client_env::{self, ClientEnv, EnvFormat};

#[derive(Debug, Clone, Args)]
pub struct EnvArgs {
    /// Host name or address clients use to reach the router
    /// [default: derived from server.listen; "localhost" when it binds every interface]
    #[arg(long, value_name = "HOST")]
    pub host: Option<String>,
    /// The proxy and CA variables for the intercepting listener instead
    #[arg(long, conflicts_with = "host")]
    pub intercept: bool,
    /// Output syntax
    #[arg(long, value_enum, default_value_t = EnvFormat::Sh)]
    pub format: EnvFormat,
}

pub fn run(cli: &Cli, args: &EnvArgs) -> anyhow::Result<()> {
    let config = cli.load_config()?;
    let (env, wsl_localhost) = if args.intercept {
        let env = ClientEnv::intercept(&config)
            .ok_or_else(|| anyhow::anyhow!("the configuration has no [intercept] table"))?;
        (env, false)
    } else {
        let host = client_env::host(&config, args.host.as_deref());
        let env = ClientEnv::gateway(&config, &client_env::base_url(&config, &host))?;
        (env, is_wsl() && host == "localhost")
    };
    print!("{}", env.render(args.format, wsl_localhost));
    Ok(())
}
