//! Deploys the commit the checkout is at. Compose labels every container
//! with the hash of the config it was made from, so the deploy keeps no
//! state of its own: a service whose running container has another hash
//! than its current config is replaced, and the rest are left alone.

use std::{thread::sleep, time::Duration};

use anyhow::Context;

use crate::{
    alert,
    checkout::Checkout,
    compose::{self, Compose},
    disk,
    env_schema::{self, Environment, Scope},
    prune, rollback,
    rollout::{self, Outcome},
    smoke, watch,
};

pub struct Settings {
    pub interval: Duration,
    pub rollout_timeout: Duration,
    pub environment: Environment,
    pub alert_url: Option<String>,
}

/// The list every host's .env is checked against, in the checkout, so a
/// commit that adds a variable to compose.yml lists it in the same deploy.
const ENV_SCHEMA: &str = "env-schema.txt";

/// The profile v1's one-off jobs are in, so `up` never starts them: the
/// deployer runs each when it is needed.
const JOBS_PROFILE: &str = "v1-jobs";
const FETCH_SEED_DATA: &str = "fetch-seed-data";
const MIGRATE: &str = "migrate";
const SEED: &str = "seed";

/// v1's API, which runs only with its databases, and which needs its
/// migrations run before a new image starts.
const API_V1: &str = "api";
const API_V2: &str = "api-v2";
const SITE: &str = "site";
const SPLIT: &str = "split";
const DEPLOYER: &str = "deployer";

/// Services that hold data and start before the rest, each waited on until
/// healthy.
const DATABASES: [&str; 2] = ["database", "elasticsearch"];

/// Services rolled without dropping a request, in this order: v1, then
/// api-v2, which forwards /v1 to it, then the site, which calls api-v2,
/// then the rollout's split decider, so a weight change drops no request.
const ROLLED: [&str; 4] = [API_V1, API_V2, SITE, SPLIT];

/// What a deploy does with the services the profiles enable.
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    databases: Vec<String>,
    /// Whether v1 runs, and so its migrations and seed with it.
    v1: bool,
    rolled: Vec<String>,
    /// Services recreated when their config changes, such as Caddy, which
    /// reloads its Caddyfile by itself.
    recreated: Vec<String>,
    deployer: bool,
}

fn plan(enabled: &[String]) -> Plan {
    let has = |name: &str| enabled.iter().any(|s| s == name);
    Plan {
        databases: DATABASES
            .iter()
            .filter(|s| has(s))
            .map(|s| (*s).to_owned())
            .collect(),
        v1: has(API_V1),
        rolled: ROLLED
            .iter()
            .filter(|s| has(s))
            .map(|s| (*s).to_owned())
            .collect(),
        recreated: enabled
            .iter()
            .filter(|s| {
                !DATABASES.contains(&s.as_str())
                    && !ROLLED.contains(&s.as_str())
                    && s.as_str() != DEPLOYER
            })
            .cloned()
            .collect(),
        deployer: has(DEPLOYER),
    }
}

/// Deploys the checkout's commit once, without pulling.
pub fn once(compose: &Compose, checkout: &Checkout, settings: &Settings) -> anyhow::Result<()> {
    checkout.check_mounted()?;
    let head = checkout.head()?;
    eprintln!("Deploying {head}");
    let result = deploy(compose, checkout, settings, &head);
    match &result {
        Ok(()) => {
            remove_unused_images(compose, checkout, settings, &head, &mut false);
        }
        Err(error) => alert::send(
            settings.alert_url.as_deref(),
            &format!("deploying {head}: {error:#}"),
        ),
    }
    result
}

/// Failures of one step in a row that alert, such as git pull failing every
/// interval: one can be a blip, three at the default interval are minutes of
/// nothing deploying.
const FAILURES_TO_ALERT: u32 = 3;

/// Failures of one step in a row.
#[derive(Debug, Default)]
struct Streak {
    failures: u32,
}

impl Streak {
    /// Counts a failure; true once per streak, when it reaches
    /// [`FAILURES_TO_ALERT`].
    fn failed(&mut self) -> bool {
        self.failures = self.failures.saturating_add(1);
        self.failures == FAILURES_TO_ALERT
    }

    /// Ends the streak; the number of failures it had when it was alerted,
    /// so the owner hears it recovered.
    fn succeeded(&mut self) -> Option<u32> {
        let failures = std::mem::take(&mut self.failures);
        (failures >= FAILURES_TO_ALERT).then_some(failures)
    }
}

/// Pulls the checkout every interval and deploys each commit it has not yet
/// deployed. A failed deploy is tried again at the next interval, and the
/// commit running when the deployer starts is deployed too, so restarting the
/// deployer deploys again. After each deploy it removes unused images
/// (src/prune.rs). It alerts when a pull or a deploy fails
/// [`FAILURES_TO_ALERT`] times in a row, and when the disk is nearly full.
pub fn forever(compose: &Compose, checkout: &Checkout, settings: &Settings) -> anyhow::Result<()> {
    checkout.check_mounted()?;
    let alert_url = settings.alert_url.as_deref();
    let mut deployed: Option<String> = None;
    // A failure is retried every interval; it is alerted once, and again
    // only when it changes or keeps failing.
    let mut alerted: Option<String> = None;
    let mut pulls = Streak::default();
    let mut deploys = Streak::default();
    let mut low_disk = false;
    let mut prune_failing = false;
    loop {
        let pulled = prune::with_room(compose, checkout, settings.environment, "git pull", || {
            checkout.pull()
        });
        match pulled {
            Ok(()) => {
                if let Some(failures) = pulls.succeeded() {
                    alert::send_titled(
                        alert_url,
                        alert::RECOVERED,
                        &format!("git pull works again after failing {failures} times in a row"),
                    );
                }
            }
            Err(error) => {
                eprintln!("error: {error:#}");
                if pulls.failed() {
                    alert::send_titled(
                        alert_url,
                        alert::STUCK,
                        &format!(
                            "git pull failed {FAILURES_TO_ALERT} times in a row, so nothing new \
                             deploys; the deployer keeps trying every interval. Last: {error:#}"
                        ),
                    );
                }
            }
        }
        low_disk = check_disk(compose, alert_url, low_disk);
        match checkout.head() {
            Ok(head) if deployed.as_ref() != Some(&head) => {
                eprintln!("Deploying {head}");
                match deploy(compose, checkout, settings, &head) {
                    Ok(()) => {
                        eprintln!("Deployed {head}");
                        if let Some(failures) = deploys.succeeded() {
                            alert::send_titled(
                                alert_url,
                                alert::RECOVERED,
                                &format!("Deployed {head} after {failures} failed tries in a row"),
                            );
                        }
                        alerted = None;
                        remove_unused_images(
                            compose,
                            checkout,
                            settings,
                            &head,
                            &mut prune_failing,
                        );
                        deployed = Some(head);
                    }
                    Err(error) => {
                        let message = format!("deploying {head}: {error:#}");
                        eprintln!("error: {message}");
                        if deploys.failed() {
                            alert::send(
                                alert_url,
                                &format!(
                                    "failed {FAILURES_TO_ALERT} times in a row, still trying every \
                                     interval: {message}"
                                ),
                            );
                            alerted = Some(message);
                        } else if alerted.as_ref() != Some(&message) {
                            alert::send(alert_url, &message);
                            alerted = Some(message);
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(error) => eprintln!("error: {error:#}"),
        }
        sleep(settings.interval);
    }
}

/// Alerts once when the disk's free share drops under [`disk::MIN_FREE`],
/// and again only after it has recovered; returns whether it is low.
fn check_disk(compose: &Compose, alert_url: Option<&str>, was_low: bool) -> bool {
    let space = match disk::space(compose.dir()) {
        Ok(space) => space,
        Err(error) => {
            eprintln!("warning: could not check the free disk space: {error:#}");
            return was_low;
        }
    };
    let free = space.free();
    if free < disk::MIN_FREE {
        if !was_low {
            let message = format!(
                "The disk is down to {}, under the {:.0}% the deployer alerts at. Deploys \
                 fail once it fills. Old images are removed after each deploy, unless that \
                 fails, which alerts too; otherwise something else may be filling it.",
                space.describe(),
                disk::MIN_FREE * 100.0
            );
            eprintln!("warning: {message}");
            alert::send_titled(alert_url, alert::LOW_DISK, &message);
        }
        true
    } else {
        was_low && free < disk::RECOVERED_FREE
    }
}

/// Removes the images nothing uses after a deploy of `head`, keeping the
/// previous pins for a rollback (src/prune.rs). A failure doesn't fail the
/// deploy, which is done, and the next deploy tries again; but the disk
/// fills while it keeps failing, so it alerts, as a low disk does, once
/// until a prune works again (`failing`), and then says so.
fn remove_unused_images(
    compose: &Compose,
    checkout: &Checkout,
    settings: &Settings,
    head: &str,
    failing: &mut bool,
) {
    let alert_url = settings.alert_url.as_deref();
    match prune::prune(compose, checkout, settings.environment, false) {
        Ok(()) => {
            if std::mem::take(failing) {
                alert::send_titled(
                    alert_url,
                    alert::RECOVERED,
                    &format!("Old images are removed again, after deploying {head}"),
                );
            }
        }
        Err(error) => {
            let message = format!(
                "Old images weren't removed after deploying {head}, so they stay on the \
                 disk until a later deploy removes them: {error:#}"
            );
            eprintln!("warning: {message}");
            if !std::mem::replace(failing, true) {
                alert::send_titled(alert_url, alert::PRUNE_FAILED, &message);
            }
        }
    }
}

fn deploy(
    compose: &Compose,
    checkout: &Checkout,
    settings: &Settings,
    head: &str,
) -> anyhow::Result<()> {
    // A rollback holds until main pins another site image.
    if rollback::active(compose.dir()) {
        let pinned = compose.pinned_image(SITE, SITE)?;
        rollback::clear_unless_pinned(compose.dir(), &pinned)?;
    }
    // Before anything changes, so a .env missing a variable keeps the old
    // containers serving.
    env_schema::check_files(
        &compose.dir().join(ENV_SCHEMA),
        &compose.dir().join(".env"),
        settings.environment,
        Scope::Everything,
    )?;
    let plan = plan(&compose.services()?);

    pull_images(compose, checkout, settings, plan.v1)?;

    if !plan.databases.is_empty() {
        let mut args = vec!["up", "-d", "--no-deps", "--wait"];
        args.extend(plan.databases.iter().map(String::as_str));
        compose.run(args)?;
    }

    if plan.v1 {
        let seed = seed_data_changed(compose)?;
        if seed {
            fetch_seed_data(compose)?;
        }
        if seed || rollout::needs_roll(compose, API_V1)? {
            run_job(compose, MIGRATE)?;
        }
        if seed {
            run_job(compose, SEED)?;
        }
    }

    let mut api_v2_changed = false;
    // The site's image before and after, when this deploy changed it on a
    // stack visitors see, for the watch and its rollback. Not while a
    // rollback is in place: that change is the rollback itself.
    let mut site_change: Option<(String, String)> = None;
    let watching = settings.environment.needs_features() && !rollback::active(compose.dir());
    for service in &plan.rolled {
        let before = if service == SITE && watching {
            running_image(compose, SITE)?
        } else {
            None
        };
        // The site caches API answers in memory by data version only, so a
        // new api-v2 gets a new site too, or pages stay stale until the data
        // changes.
        let force = service == SITE && api_v2_changed;
        let outcome = rollout::roll(compose, service, force, settings.rollout_timeout)?;
        if service == API_V2 && outcome != Outcome::Unchanged {
            api_v2_changed = true;
        }
        if let (Outcome::Replaced, Some(before)) = (outcome, before)
            && let Some(after) = running_image(compose, SITE)?
            && after != before
        {
            site_change = Some((before, after));
        }
    }

    if !plan.recreated.is_empty() {
        let mut args = vec!["up", "-d", "--no-deps"];
        args.extend(plan.recreated.iter().map(String::as_str));
        compose.run(&args)?;
        // Only now, once a replacement such as a renamed Caddy is up, remove
        // the containers of services the stack no longer has.
        args.push("--remove-orphans");
        compose.run(&args)?;
    }

    // What visitors get, on the stacks they see. The deployer is replaced
    // even when this fails, and the replacement checks again.
    let smoke = if settings.environment.needs_features() && plan.rolled.iter().any(|s| s == SITE) {
        if let Some((previous, new)) = &site_change {
            let split = plan.rolled.iter().any(|s| s == SPLIT);
            let superseded = || newer_site_pin(checkout, settings.environment);
            if let Err(reason) = watch::watch(compose, split, &superseded) {
                roll_back_site(compose, settings, head, previous, new, &reason)?;
            }
        }
        smoke::check(smoke::SITE)
    } else {
        Ok(())
    };

    if plan.deployer && rollout::needs_roll(compose, DEPLOYER)? {
        eprintln!("The deployer's config changed; replacing it");
        compose.run([
            "run",
            "-d",
            "--rm",
            "--no-deps",
            DEPLOYER,
            "replace-deployer",
        ])?;
    }
    smoke
}

/// Pulls the pinned images first, so a missing one fails the deploy before
/// anything changes. A full disk gets one prune and another try.
fn pull_images(
    compose: &Compose,
    checkout: &Checkout,
    settings: &Settings,
    v1: bool,
) -> anyhow::Result<()> {
    let pull = |args: &[&str]| {
        prune::with_room(
            compose,
            checkout,
            settings.environment,
            "Pulling images",
            || compose.run_noting_space(args),
        )
    };
    pull(&["pull", "--quiet"])?;
    if v1 {
        pull(&[
            "--profile",
            JOBS_PROFILE,
            "pull",
            "--quiet",
            FETCH_SEED_DATA,
            MIGRATE,
            SEED,
        ])?;
    }
    Ok(())
}

/// Whether main pins another site image for this environment than the
/// checkout does, after a fetch. A failure to tell is a no, so the watch
/// goes on.
fn newer_site_pin(checkout: &Checkout, environment: Environment) -> bool {
    let Some(file) = environment.pins_file() else {
        return false;
    };
    let moved = checkout.fetch().and_then(|()| {
        Ok(site_pin_moved(
            &checkout.show("HEAD", file)?,
            &checkout.show("@{u}", file)?,
        ))
    });
    moved.unwrap_or_else(|error| {
        eprintln!("Watch: could not check main for a newer site pin: {error:#}");
        false
    })
}

/// The site-v2 image a pins file names.
fn site_image(pins: &str) -> Option<&str> {
    prune::pinned(pins, "ghcr.io/madgrades/site-v2")
}

/// Whether `upstream` pins another site image than `here`. Other changes,
/// such as an api-v2 pin, don't end the watch.
fn site_pin_moved(here: &str, upstream: &str) -> bool {
    match (site_image(here), site_image(upstream)) {
        (Some(here), Some(upstream)) => here != upstream,
        _ => false,
    }
}

/// The image `service`'s running container was made from, as its config
/// named it (a pinned reference), or `None` when none runs.
fn running_image(compose: &Compose, service: &str) -> anyhow::Result<Option<String>> {
    let Some(id) = compose.containers(service, false)?.into_iter().next() else {
        return Ok(None);
    };
    let image = compose::docker(["inspect", "-f", "{{.Config.Image}}", &id])?;
    Ok(Some(image.trim().to_owned()))
}

/// Puts the site back on `previous` until the checkout moves on, and tells
/// the owner. Main's next pin replaces it: the automatic re-pin
/// (.github/workflows/verify-deploy.yml) or a fix.
fn roll_back_site(
    compose: &Compose,
    settings: &Settings,
    head: &str,
    previous: &str,
    new: &str,
    reason: &anyhow::Error,
) -> anyhow::Result<()> {
    let reason = format!("{reason:#}");
    eprintln!("Rolling the site back to {previous}: {reason}");
    rollback::check_image(previous)?;
    rollback::write(
        compose.dir(),
        &rollback::render(head, new, previous, &reason),
    )?;
    rollout::roll(compose, SITE, false, settings.rollout_timeout)
        .context("rolling the site back")?;
    alert::send(
        settings.alert_url.as_deref(),
        &format!("Rolled the site back from {new} to {previous} after deploying {head}: {reason}"),
    );
    Ok(())
}

/// Whether the seed data's image differs from the one its last run used, or
/// it never ran.
fn seed_data_changed(compose: &Compose) -> anyhow::Result<bool> {
    let ran = compose.containers(FETCH_SEED_DATA, true)?;
    let [last] = ran.as_slice() else {
        return Ok(true);
    };
    let had = compose::docker(["inspect", "-f", "{{.Image}}", last])?;
    let image = compose.image(JOBS_PROFILE, FETCH_SEED_DATA)?;
    let want = compose::docker(["image", "inspect", "-f", "{{.Id}}", &image])?;
    Ok(had.trim() != want.trim())
}

/// Copies the pinned seed data into its volume. Run with `up`, not `run`, so
/// its container stays to record which image it came from.
fn fetch_seed_data(compose: &Compose) -> anyhow::Result<()> {
    eprintln!("Fetching the seed data");
    compose.run([
        "--profile",
        JOBS_PROFILE,
        "up",
        "--no-deps",
        "--no-log-prefix",
        "--exit-code-from",
        FETCH_SEED_DATA,
        FETCH_SEED_DATA,
    ])
}

fn run_job(compose: &Compose, job: &str) -> anyhow::Result<()> {
    eprintln!("Running {job}");
    compose
        .run(["--profile", JOBS_PROFILE, "run", "--rm", "--no-deps", job])
        .with_context(|| format!("v1's {job}"))
}

/// Fetches the seed data, migrates and seeds, whether or not it changed.
pub fn reseed(compose: &Compose) -> anyhow::Result<()> {
    compose.run([
        "up",
        "-d",
        "--no-deps",
        "--wait",
        DATABASES[0],
        DATABASES[1],
    ])?;
    fetch_seed_data(compose)?;
    run_job(compose, MIGRATE)?;
    run_job(compose, SEED)
}

/// Recreates the deployer from its current config, after a moment for the
/// deployer that started this to finish its deploy.
pub fn replace_deployer(compose: &Compose) -> anyhow::Result<()> {
    sleep(Duration::from_secs(5));
    compose.run(["up", "-d", "--no-deps", DEPLOYER])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    const PINS: &str = "services:
  api-v2:
    image: ghcr.io/madgrades/api-v2:sha-aaa@sha256:111
  site:
    image: ghcr.io/madgrades/site-v2:sha-bbb@sha256:222
";

    #[test]
    fn finds_the_site_pin() {
        assert_eq!(
            site_image(PINS),
            Some("ghcr.io/madgrades/site-v2:sha-bbb@sha256:222")
        );
        assert_eq!(site_image("services: {}"), None);
    }

    #[test]
    fn only_a_new_site_pin_supersedes_the_watch() {
        assert!(!site_pin_moved(PINS, PINS));
        let api_only = PINS.replace("sha-aaa@sha256:111", "sha-ccc@sha256:333");
        assert!(!site_pin_moved(PINS, &api_only));
        let site = PINS.replace("sha-bbb@sha256:222", "sha-ddd@sha256:444");
        assert!(site_pin_moved(PINS, &site));
        assert!(!site_pin_moved(PINS, "services: {}"));
    }

    #[test]
    fn a_streak_alerts_once_at_the_limit_and_then_its_recovery() {
        let mut streak = Streak::default();
        assert!(!streak.failed());
        assert!(!streak.failed());
        assert_eq!(streak.succeeded(), None);
        let alerts: Vec<bool> = (0..5).map(|_| streak.failed()).collect();
        assert_eq!(alerts, [false, false, true, false, false]);
        assert_eq!(streak.succeeded(), Some(5));
        assert_eq!(streak.succeeded(), None);
    }

    #[test]
    fn production_plan() {
        let enabled = names(&[
            "elasticsearch",
            "caddy",
            "database",
            "api-v2",
            "api",
            "deployer",
        ]);
        assert_eq!(
            plan(&enabled),
            Plan {
                databases: names(&["database", "elasticsearch"]),
                v1: true,
                rolled: names(&["api", "api-v2"]),
                recreated: names(&["caddy"]),
                deployer: true,
            }
        );
    }

    #[test]
    fn production_plan_with_the_rollout() {
        let enabled = names(&[
            "elasticsearch",
            "caddy",
            "split",
            "database",
            "site",
            "api-v2",
            "api",
            "deployer",
        ]);
        let plan = plan(&enabled);
        assert_eq!(plan.rolled, names(&["api", "api-v2", "site", "split"]));
        assert_eq!(plan.recreated, names(&["caddy"]));
    }

    #[test]
    fn beta_plan() {
        let enabled = names(&["site", "api-v2", "caddy", "tune-routes", "deployer"]);
        assert_eq!(
            plan(&enabled),
            Plan {
                databases: vec![],
                v1: false,
                rolled: names(&["api-v2", "site"]),
                recreated: names(&["caddy", "tune-routes"]),
                deployer: true,
            }
        );
    }
}
