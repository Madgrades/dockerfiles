//! The tools the Madgrades stack runs in its own containers (compose.yml):
//! the deployer, which deploys each new commit of the checkout it watches,
//! the split decider, which picks madgrades.com's variant per request during
//! the v2 rollout, the route tuner, which keeps a larger initial TCP window
//! on the host's default routes, and the abuse detector, which blocks
//! clients that ignore api-v2's rate limits. They drive the `docker` and
//! `ip` commands, so the image needs nothing else installed on the host.

mod abusers;
mod alert;
mod checkout;
mod compose;
mod deploy;
mod disk;
mod env_schema;
mod prune;
mod rollback;
mod rollout;
mod routes;
mod smoke;
mod split;
mod watch;

use std::{path::PathBuf, process::ExitCode, time::Duration};

use clap::{Parser, Subcommand};

use crate::{
    checkout::Checkout,
    compose::Compose,
    env_schema::{Environment, Scope},
};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pull the checkout every interval and deploy each new commit: run v1's
    /// migrations and reseed when its data changed, roll the services that
    /// can be rolled, recreate the rest, then remove unused images. The
    /// current directory is the checkout, mounted at the same path as on the
    /// host.
    Deploy {
        /// Seconds between pulls.
        #[arg(long, env = "MADGRADES_DEPLOY_INTERVAL", default_value_t = 60)]
        interval: u64,
        /// Seconds a new container gets to turn healthy during a rollout.
        #[arg(long, env = "MADGRADES_ROLLOUT_TIMEOUT", default_value_t = 300)]
        rollout_timeout: u64,
        /// Deploy the current commit once, without pulling, and exit.
        #[arg(long)]
        once: bool,
        /// Where the stack runs, pinned in compose.<environment>.yml. Beta
        /// and production need every feature variable in .env and get a
        /// smoke check after each deploy.
        #[arg(long, value_enum, env = "MADGRADES_ENV", default_value = "dev")]
        environment: Environment,
        /// Where to POST a message when a deploy fails, a pull or deploy
        /// keeps failing or the disk is nearly full, such as an ntfy.sh
        /// topic; the log only without it.
        #[arg(long, env = "MADGRADES_ALERT_URL")]
        alert_url: Option<String>,
    },
    /// Check a .env against env-schema.txt, as every deploy does first:
    /// every required (and in beta and production, feature) variable its
    /// profiles need is set, and every variable in it is listed. Prints
    /// names only, never values.
    CheckEnv {
        #[arg(long, default_value = ".env")]
        env_file: PathBuf,
        #[arg(long, default_value = "env-schema.txt")]
        schema: PathBuf,
        #[arg(long, value_enum, env = "MADGRADES_ENV", default_value = "dev")]
        environment: Environment,
        /// Only check that every name is listed, as for .env.example.
        #[arg(long)]
        names_only: bool,
    },
    /// Replace one service's container without dropping a request.
    Rollout {
        /// Replace it even when its config is unchanged, such as to clear a
        /// cache.
        #[arg(long)]
        force: bool,
        /// Seconds the new container gets to turn healthy.
        #[arg(long, env = "MADGRADES_ROLLOUT_TIMEOUT", default_value_t = 300)]
        timeout: u64,
        service: String,
    },
    /// Load v1's seed data into its databases again, even when unchanged.
    Reseed,
    /// Remove the stack's images that no container uses, keeping every
    /// image the checkout names and the image each of its repositories had
    /// pinned before, as the deployer does after each deploy (src/prune.rs).
    /// Never touches volumes.
    PruneImages {
        #[arg(long, value_enum, env = "MADGRADES_ENV", default_value = "dev")]
        environment: Environment,
        /// Only list what would be removed.
        #[arg(long)]
        dry_run: bool,
    },
    /// Recreate the deployer service from its current config. The deployer
    /// runs this in a one-off container of its own service, which outlives
    /// the deployer it replaces.
    ReplaceDeployer,
    /// Decide which variant of madgrades.com each request gets during the v2
    /// rollout, for Caddy's forward_auth (src/split.rs).
    Split {
        /// The share of visitors who get the new variant, 0 to 100, with at
        /// most two decimals.
        #[arg(long, env = "ROLLOUT_NEW_PERCENT")]
        new_percent: String,
        /// "classic" sends everyone without an explicit choice to classic.
        #[arg(long, env = "ROLLOUT_FORCE", default_value = "")]
        force: String,
        /// Mixed into every bucket's hash; changing it reshuffles everyone.
        #[arg(long, env = "ROLLOUT_SALT")]
        salt: String,
        #[arg(long, default_value = "0.0.0.0:8080")]
        listen: String,
    },
    /// Block clients that keep calling after api-v2's rate limits refuse
    /// them, for a day (src/abusers.rs); list and lift the blocks.
    Abusers {
        /// The folder with the state and the Caddyfile piece Caddy imports.
        #[arg(long, env = "MADGRADES_ABUSERS_DIR", default_value = "/blocklist")]
        dir: PathBuf,
        #[command(subcommand)]
        action: abusers::Action,
    },
    /// Keep the initial congestion and receive windows at WINDOW packets on
    /// the default IPv4 and IPv6 routes, checking every interval, since a
    /// DHCP renewal or router advert brings a route back without them.
    TuneRoutes {
        #[arg(long, env = "MADGRADES_INITCWND", default_value_t = 40)]
        window: u32,
        /// Seconds between checks.
        #[arg(long, env = "MADGRADES_TUNE_ROUTES_INTERVAL", default_value_t = 300)]
        interval: u64,
        /// Check once and exit.
        #[arg(long)]
        once: bool,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> anyhow::Result<()> {
    match command {
        Command::Deploy {
            interval,
            rollout_timeout,
            once,
            environment,
            alert_url,
        } => {
            let dir = current_dir()?;
            let compose = Compose::new(dir.clone());
            let checkout = Checkout::open(dir)?;
            let settings = deploy::Settings {
                interval: Duration::from_secs(interval),
                rollout_timeout: Duration::from_secs(rollout_timeout),
                environment,
                alert_url,
            };
            if once {
                deploy::once(&compose, &checkout, &settings)
            } else {
                deploy::forever(&compose, &checkout, &settings)
            }
        }
        Command::Rollout {
            force,
            timeout,
            service,
        } => {
            let compose = Compose::new(current_dir()?);
            rollout::roll(&compose, &service, force, Duration::from_secs(timeout)).map(drop)
        }
        Command::CheckEnv {
            env_file,
            schema,
            environment,
            names_only,
        } => {
            let scope = if names_only {
                Scope::Names
            } else {
                Scope::Everything
            };
            env_schema::check_files(&schema, &env_file, environment, scope)?;
            eprintln!("{} meets {}", env_file.display(), schema.display());
            Ok(())
        }
        Command::Reseed => deploy::reseed(&Compose::new(current_dir()?)),
        Command::PruneImages {
            environment,
            dry_run,
        } => {
            let dir = current_dir()?;
            let checkout = Checkout::open(dir.clone())?;
            prune::prune(&Compose::new(dir), &checkout, environment, dry_run)
        }
        Command::ReplaceDeployer => deploy::replace_deployer(&Compose::new(current_dir()?)),
        Command::Split {
            new_percent,
            force,
            salt,
            listen,
        } => split::server::serve(split::Config::parse(&new_percent, &force, &salt)?, &listen),
        Command::Abusers { dir, action } => abusers::run(action, dir),
        Command::TuneRoutes {
            window,
            interval,
            once,
        } => {
            if once {
                routes::tune(window)
            } else {
                routes::tune_forever(window, Duration::from_secs(interval))
            }
        }
    }
}

fn current_dir() -> anyhow::Result<PathBuf> {
    Ok(std::env::current_dir()?)
}
