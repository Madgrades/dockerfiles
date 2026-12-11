//! Replaces a Compose service's container without dropping a request. It
//! starts a second container with the service's current config beside the
//! old one, waits until Docker reports the new one healthy (the image's
//! HEALTHCHECK), then stops the old one, which stops accepting connections
//! and finishes its requests in flight within the service's
//! `stop_grace_period`. Clients reach the service by its Docker DNS name,
//! which lists both containers while they overlap, and Caddy (Go) and the
//! site (Node) try the next address when one refuses. When the new container
//! isn't healthy in time, it is removed and the old one keeps serving.
//!
//! These are the steps of the docker-rollout plugin
//! (github.com/wowu/docker-rollout), kept here so a host needs no plugin.

use std::{
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::bail;

use crate::compose::{self, Compose};

/// What a rollout did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing ran, so it started the service.
    Started,
    /// The running container already had the current config.
    Unchanged,
    /// A new container replaced the old one.
    Replaced,
}

/// How long a container from an image without a healthcheck runs before it
/// counts as healthy, which is what deploys did before the healthchecks.
const NO_HEALTHCHECK_GRACE: Duration = Duration::from_secs(10);

/// Whether `service` has no running container, or one made from a config
/// other than its current one.
pub fn needs_roll(compose: &Compose, service: &str) -> anyhow::Result<bool> {
    let running = compose.containers(service, false)?;
    if running.is_empty() {
        return Ok(true);
    }
    let want = compose.config_hash(service)?;
    for id in &running {
        if config_hash(id)? != want {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The config hash Compose labelled container `id` with.
pub fn config_hash(id: &str) -> anyhow::Result<String> {
    Ok(compose::docker([
        "inspect",
        "-f",
        "{{index .Config.Labels \"com.docker.compose.config-hash\"}}",
        id,
    ])?
    .trim()
    .to_owned())
}

/// Rolls `service` onto its current config, or with `force` onto a fresh
/// container even when its config is unchanged.
pub fn roll(
    compose: &Compose,
    service: &str,
    force: bool,
    timeout: Duration,
) -> anyhow::Result<Outcome> {
    let old = compose.containers(service, false)?;
    if old.is_empty() {
        eprintln!("{service} isn't running; starting it");
        compose.run(["up", "-d", "--no-deps", service])?;
        return Ok(Outcome::Started);
    }
    if !force && !needs_roll(compose, service)? {
        eprintln!("{service} is up to date");
        return Ok(Outcome::Unchanged);
    }

    eprintln!("Rolling {service}: starting a new container beside {old:?}");
    let scale = format!("{service}={}", old.len() + 1);
    compose.run([
        "up",
        "-d",
        "--no-deps",
        "--no-recreate",
        "--scale",
        &scale,
        service,
    ])?;
    let new: Vec<String> = compose
        .containers(service, false)?
        .into_iter()
        .filter(|id| !old.contains(id))
        .collect();
    let [new] = new.as_slice() else {
        bail!("expected one new {service} container, found {new:?}");
    };

    if let Err(error) = wait_healthy(new, timeout) {
        eprintln!("{error:#}; keeping {old:?}");
        compose::print_logs(new);
        compose::docker(["rm", "-f", new])?;
        return Err(error.context(format!("rolling {service}")));
    }

    eprintln!("{new} is healthy; stopping {old:?}");
    // docker stop waits up to the stop_grace_period Compose set on the
    // container.
    compose::docker(["stop"].into_iter().chain(old.iter().map(String::as_str)))?;
    compose::docker(["rm"].into_iter().chain(old.iter().map(String::as_str)))?;
    eprintln!("Rolled {service}");
    Ok(Outcome::Replaced)
}

/// A container's health, as `docker inspect` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Health {
    Starting,
    Healthy,
    Unhealthy,
    /// The image has no healthcheck.
    Unchecked,
}

impl Health {
    /// Parses the output of [`HEALTH_FORMAT`].
    fn parse(text: &str) -> anyhow::Result<Self> {
        match text.trim() {
            "starting" => Ok(Self::Starting),
            "healthy" => Ok(Self::Healthy),
            "unhealthy" => Ok(Self::Unhealthy),
            "none" => Ok(Self::Unchecked),
            other => bail!("unknown health {other:?}"),
        }
    }
}

const HEALTH_FORMAT: &str =
    "{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}} {{.State.Running}}";

/// Waits until container `id` is healthy, or fails when it turns unhealthy,
/// stops, or isn't healthy within `timeout`.
fn wait_healthy(id: &str, timeout: Duration) -> anyhow::Result<()> {
    let started = Instant::now();
    loop {
        let out = compose::docker(["inspect", "-f", HEALTH_FORMAT, id])?;
        let (health, running) = out.trim().split_once(' ').unwrap_or((out.trim(), ""));
        match Health::parse(health)? {
            Health::Healthy => return Ok(()),
            Health::Unhealthy => bail!("the new container {id} is unhealthy"),
            Health::Unchecked if started.elapsed() >= NO_HEALTHCHECK_GRACE => {
                eprintln!("{id} has no healthcheck; it has run {NO_HEALTHCHECK_GRACE:?}");
                return Ok(());
            }
            Health::Starting | Health::Unchecked => {}
        }
        if running != "true" {
            bail!("the new container {id} stopped");
        }
        if started.elapsed() >= timeout {
            bail!("the new container {id} wasn't healthy within {timeout:?}");
        }
        sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_health() {
        assert_eq!(Health::parse("healthy\n").unwrap(), Health::Healthy);
        assert_eq!(Health::parse("starting").unwrap(), Health::Starting);
        assert_eq!(Health::parse("unhealthy").unwrap(), Health::Unhealthy);
        assert_eq!(Health::parse("none").unwrap(), Health::Unchecked);
        assert!(Health::parse("").is_err());
    }
}
