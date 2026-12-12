//! The watch after a beta or production deploy that replaced the site: for
//! ten minutes the site must stay ready and, where the v2 rollout's split
//! runs, the new variant's 5xx rate must stay at or under 0.5%. When either
//! fails, the deployer puts the site back on the image it replaced
//! (src/rollback.rs), so a bad automatic pin is undone without anyone
//! watching.
//!
//! The deployer deploys nothing else while it watches, so when main pins a
//! newer site image the watch ends early, as a pass, and the newer image
//! gets its own watch. It ends early only after a tick whose checks passed:
//! a failing watch always rolls back.

use std::{
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::bail;

use crate::{compose::Compose, smoke};

/// How long, and how often, the site is checked after a deploy.
pub const LENGTH: Duration = Duration::from_secs(600);
const EVERY: Duration = Duration::from_secs(30);

/// `/readyz` failing this many checks in a row fails the watch: one slow
/// answer from UptimeRobot makes a single check fail for a minute (see
/// src/smoke.rs), which is no reason to roll back.
const READY_FAILURES: u32 = 3;

/// The new variant's 5xx rate that fails the watch, over every request it
/// served since the deploy, and the fewest errors that count, so one error
/// in the first few requests doesn't.
const MAX_ERROR_RATE: f64 = 0.005;
const MIN_ERRORS: u64 = 3;

/// Caddy's access log for the split host (caddy/Caddyfile, `log split`).
const CADDY: &str = "caddy";
const SPLIT_LOG: &str = "/data/logs/split.log";

/// Requests the new variant answered since the deploy, and how many of
/// them were 5xx.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub requests: u64,
    pub errors: u64,
}

/// Counts the requests the new variant answered in lines of Caddy's split
/// log. Lines that don't parse are skipped: a line cut off at the end of
/// the read is complete at the next one.
pub fn count(log: &str) -> Counts {
    let mut counts = Counts::default();
    for line in log.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if entry.get("variant").and_then(serde_json::Value::as_str) != Some("new") {
            continue;
        }
        let Some(status) = entry.get("status").and_then(serde_json::Value::as_u64) else {
            continue;
        };
        counts.requests += 1;
        if status >= 500 {
            counts.errors += 1;
        }
    }
    counts
}

/// Fails when the 5xx rate is over the limit.
pub fn judge_errors(counts: Counts) -> anyhow::Result<()> {
    if counts.errors < MIN_ERRORS || counts.requests == 0 {
        return Ok(());
    }
    #[allow(clippy::cast_precision_loss)]
    let rate = counts.errors as f64 / counts.requests as f64;
    if rate > MAX_ERROR_RATE {
        bail!(
            "the new variant answered {} of {} requests with 5xx ({:.2}%, over {:.1}%)",
            counts.errors,
            counts.requests,
            rate * 100.0,
            MAX_ERROR_RATE * 100.0
        );
    }
    Ok(())
}

/// Consecutive `/readyz` failures, failing at [`READY_FAILURES`].
#[derive(Debug, Default)]
pub struct Readiness {
    failures: u32,
}

impl Readiness {
    pub fn record(&mut self, result: anyhow::Result<()>) -> anyhow::Result<()> {
        match result {
            Ok(()) => {
                self.failures = 0;
                Ok(())
            }
            Err(error) => {
                self.failures += 1;
                eprintln!(
                    "Watch: /readyz check failed ({} of {READY_FAILURES} in a row): {error:#}",
                    self.failures
                );
                if self.failures >= READY_FAILURES {
                    return Err(
                        error.context(format!("/readyz failed {READY_FAILURES} checks in a row"))
                    );
                }
                Ok(())
            }
        }
    }
}

/// Where the split log's new lines start: its size when the watch began.
/// A log rolled over since then is read from its start.
struct SplitLog<'a> {
    compose: &'a Compose,
    start: u64,
}

impl<'a> SplitLog<'a> {
    fn open(compose: &'a Compose) -> anyhow::Result<Self> {
        Ok(Self {
            compose,
            start: Self::size(compose)?,
        })
    }

    fn size(compose: &Compose) -> anyhow::Result<u64> {
        let out = compose.output([
            "exec",
            "-T",
            CADDY,
            "sh",
            "-c",
            &format!("wc -c < {SPLIT_LOG} 2>/dev/null || echo 0"),
        ])?;
        Ok(out.trim().parse()?)
    }

    fn since_start(&self) -> anyhow::Result<String> {
        let from = if Self::size(self.compose)? < self.start {
            1
        } else {
            self.start + 1
        };
        self.compose.output([
            "exec",
            "-T",
            CADDY,
            "sh",
            "-c",
            &format!("tail -c +{from} {SPLIT_LOG} 2>/dev/null || true"),
        ])
    }
}

/// How a watch that found no reason to roll back ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The site stayed healthy for [`LENGTH`].
    Passed,
    /// Main pins a newer site image, which gets its own watch.
    Superseded,
}

/// Checks the site every [`EVERY`] for [`LENGTH`], and the new variant's
/// 5xx rate too when `split` (production during the rollout). Fails with
/// the first reason to roll back; ends early once `superseded` says main
/// pins a newer site image.
pub fn watch(
    compose: &Compose,
    split: bool,
    superseded: &dyn Fn() -> bool,
) -> anyhow::Result<Ended> {
    eprintln!("Watching the site for {LENGTH:?}");
    let log = if split {
        Some(SplitLog::open(compose)?)
    } else {
        None
    };
    let started = Instant::now();
    let mut readiness = Readiness::default();
    loop {
        sleep(EVERY);
        readiness.record(smoke::ready(smoke::SITE))?;
        if let Some(log) = &log {
            match log.since_start() {
                Ok(lines) => judge_errors(count(&lines))?,
                // Not being able to read the log is no evidence against the
                // site; the readiness checks go on.
                Err(error) => eprintln!("Watch: could not read the split log: {error:#}"),
            }
        }
        if started.elapsed() >= LENGTH {
            eprintln!("Watch passed: the site stayed ready for {LENGTH:?}");
            return Ok(Ended::Passed);
        }
        if superseded() {
            eprintln!(
                "Watch ended after {:?}: main pins a newer site image, which gets its own watch",
                started.elapsed()
            );
            return Ok(Ended::Superseded);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(variant: &str, status: u16) -> String {
        format!(
            r#"{{"ts":1765500000.1,"request":{{"uri":"/"}},"status":{status},"variant":"{variant}"}}"#
        )
    }

    #[test]
    fn counts_only_the_new_variant() {
        let log = [
            line("new", 200),
            line("new", 502),
            line("classic", 500),
            line("", 302),
            "{\"cut off".to_owned(),
        ]
        .join("\n");
        assert_eq!(
            count(&log),
            Counts {
                requests: 2,
                errors: 1
            }
        );
    }

    #[test]
    fn a_rate_over_half_a_percent_fails() {
        assert!(
            judge_errors(Counts {
                requests: 1000,
                errors: 5
            })
            .is_ok()
        );
        let error = judge_errors(Counts {
            requests: 1000,
            errors: 6,
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("6 of 1000"), "{error}");
    }

    #[test]
    fn a_few_errors_early_on_dont_count() {
        assert!(
            judge_errors(Counts {
                requests: 10,
                errors: 2
            })
            .is_ok()
        );
        assert!(
            judge_errors(Counts {
                requests: 10,
                errors: 3
            })
            .is_err()
        );
    }

    #[test]
    fn readiness_fails_after_three_in_a_row() {
        let mut readiness = Readiness::default();
        assert!(readiness.record(Err(anyhow::anyhow!("503"))).is_ok());
        assert!(readiness.record(Err(anyhow::anyhow!("503"))).is_ok());
        assert!(readiness.record(Ok(())).is_ok());
        assert!(readiness.record(Err(anyhow::anyhow!("503"))).is_ok());
        assert!(readiness.record(Err(anyhow::anyhow!("503"))).is_ok());
        assert!(readiness.record(Err(anyhow::anyhow!("503"))).is_err());
    }
}
