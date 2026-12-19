//! Blocks clients that keep calling after api-v2's rate limits refuse them,
//! for a day, without anyone watching (docs/DECISIONS.md, "Abusive clients
//! are blocked from api-v2's own summaries").
//!
//! Every minute the watcher reads the last half hour of api-v2's log, where
//! api-v2 summarizes each busy caller's calls every ten minutes
//! (src/abusers/summary.rs), applies the rule (src/abusers/rule.rs) and
//! blocks each offending IPv4 address for [`state::BLOCK_SECONDS`]: it
//! writes the address into a Caddyfile piece that caddy/Caddyfile imports
//! and Caddy's `--watch` reloads. IPv6 ranges, UW-Madison, our own networks
//! and verified crawlers are never blocked, only logged and reported once
//! a day (src/abusers/exempt.rs). Every decision goes to the log, to
//! `history.log` beside the state, and to MADGRADES_ALERT_URL.

mod clock;
mod exempt;
mod prefix;
mod rule;
mod state;
mod summary;

use std::{
    io::Write,
    net::Ipv4Addr,
    path::PathBuf,
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::bail;
use clap::Subcommand;

use crate::{alert, compose::Compose};
use exempt::Crawlers;
use rule::Decision;
use state::{Entry, Store};
use summary::Network;

#[derive(Subcommand)]
pub enum Action {
    /// Read api-v2's call rate summaries every interval and block each
    /// offender for a day.
    Watch {
        /// Seconds between reads of the log.
        #[arg(long, default_value_t = 60)]
        interval: u64,
        /// Read once and exit.
        #[arg(long)]
        once: bool,
        /// Only print what it would do; change nothing, alert nobody.
        #[arg(long)]
        dry_run: bool,
        /// Where to POST a message about each block and each offender that
        /// isn't blocked, such as an ntfy.sh topic.
        #[arg(long, env = "MADGRADES_ALERT_URL")]
        alert_url: Option<String>,
    },
    /// List the current blocks and reports, with when each ends and why.
    List,
    /// Block an IPv4 address for a day, as the watcher does; UW-Madison's
    /// and local addresses are refused.
    Block {
        address: Ipv4Addr,
        #[arg(long, default_value = "blocked by hand")]
        reason: String,
    },
    /// Lift blocks now. The summaries from before stop counting, so the
    /// address is blocked again only if it keeps going.
    Release {
        addresses: Vec<Ipv4Addr>,
        /// Lift every block.
        #[arg(long, conflicts_with = "addresses")]
        all: bool,
    },
}

/// How often the crawlers' lists are read again.
const CRAWLERS_EVERY: Duration = Duration::from_hours(24);
/// Failed reads in a row before an alert.
const FAILURES_TO_ALERT: u32 = 3;

pub fn run(action: Action, dir: PathBuf) -> anyhow::Result<()> {
    let store = Store::new(dir);
    match action {
        Action::Watch {
            interval,
            once,
            dry_run,
            alert_url,
        } => {
            let compose = Compose::new(std::env::current_dir()?);
            let alert_url = if dry_run { None } else { alert_url };
            watch(
                &compose,
                &store,
                Duration::from_secs(interval),
                once,
                dry_run,
                alert_url.as_deref(),
            )
        }
        Action::List => list(&store),
        Action::Block { address, reason } => block_by_hand(&store, address, &reason),
        Action::Release { addresses, all } => release(&store, &addresses, all),
    }
}

fn watch(
    compose: &Compose,
    store: &Store,
    interval: Duration,
    once: bool,
    dry_run: bool,
    alert_url: Option<&str>,
) -> anyhow::Result<()> {
    eprintln!(
        "Watching api-v2's call rates: an IPv4 address refused in {} summaries in a row at {} \
         or more calls a minute is blocked for a day",
        rule::WINDOWS,
        rule::MIN_PER_MINUTE
    );
    let mut crawlers = Crawlers::load(store.dir());
    let mut crawlers_read = Instant::now();
    let mut failures = 0;
    loop {
        if crawlers_read.elapsed() >= CRAWLERS_EVERY {
            crawlers = Crawlers::load(store.dir());
            crawlers_read = Instant::now();
        }
        match tick(compose, store, &crawlers, dry_run, alert_url) {
            Ok(()) => failures = 0,
            Err(error) if once => return Err(error),
            Err(error) => {
                failures += 1;
                eprintln!("error: could not check api-v2's call rates: {error:#}");
                if failures == FAILURES_TO_ALERT {
                    alert::send_titled(
                        alert_url,
                        alert::ABUSERS_STUCK,
                        &format!(
                            "The abuse detector failed {FAILURES_TO_ALERT} times in a row, so \
                             nothing is blocked automatically until it works again. Last: {error:#}"
                        ),
                    );
                }
            }
        }
        if once {
            return Ok(());
        }
        sleep(interval);
    }
}

/// Reads the log once, ends the blocks and reports that are over, and acts
/// on each new offender.
fn tick(
    compose: &Compose,
    store: &Store,
    crawlers: &Crawlers,
    dry_run: bool,
    alert_url: Option<&str>,
) -> anyhow::Result<()> {
    let since = format!("{}m", rule::LOOKBACK_MINUTES);
    let log = compose.output(["logs", "--no-color", "--since", &since, "api-v2"])?;
    let summaries = summary::parse(&log);
    if summaries.is_empty() {
        // api-v2 logs one every ten minutes while anyone calls it; none at
        // all may mean its log format changed, which blocks nothing.
        eprintln!(
            "warning: no call rate summaries in api-v2's last {} minutes of log",
            rule::LOOKBACK_MINUTES
        );
    }
    let now = clock::now();
    let mut locked = store.lock()?;
    let record = |line: &str| {
        if dry_run {
            eprintln!("dry run: {line}");
        } else {
            store.record(now, line);
        }
    };
    for ended in locked.state.expire(now) {
        match ended {
            Entry::Block { address, .. } => {
                record(&format!("unblocked {address}: its day is over"));
            }
            Entry::Report { network, .. } => record(&format!("report on {network} is over")),
            Entry::Release { .. } => {}
        }
    }
    let offenders = rule::offenders(&summaries, now, |network| locked.state.released_at(network));
    for offender in offenders {
        let network = offender.network;
        if locked.state.handled(&network) {
            continue;
        }
        let evidence = offender.evidence();
        let until = now + state::BLOCK_SECONDS;
        let (entry, title, line) = match rule::decide(&network, crawlers) {
            Decision::Block(address) => (
                Entry::Block {
                    address,
                    since: now,
                    until,
                    reason: evidence.clone(),
                },
                alert::ABUSER_BLOCKED,
                format!(
                    "blocked {address} until {}: {evidence}",
                    clock::format_utc(until)
                ),
            ),
            Decision::ReportRange => (
                Entry::Report {
                    network,
                    since: now,
                    until,
                    reason: format!("an IPv6 /56, not one address: {evidence}"),
                },
                alert::ABUSER_NOT_BLOCKED,
                format!(
                    "would block {network}, but it is an IPv6 /56, which may be many visitors, and \
                     api-v2 doesn't log the exact address; not blocked, add it to \
                     MADGRADES_BLOCKED_IPS by hand if it must be: {evidence}"
                ),
            ),
            Decision::Exempt(exemption) => (
                Entry::Report {
                    network,
                    since: now,
                    until,
                    reason: format!("exempt, {exemption}: {evidence}"),
                },
                alert::ABUSER_NOT_BLOCKED,
                format!("would block {network}, but it is exempt as {exemption}: {evidence}"),
            ),
        };
        record(&line);
        alert::send_titled(alert_url, title, &line);
        locked.state.entries.push(entry);
    }
    if !dry_run {
        locked.save()?;
    }
    Ok(())
}

fn list(store: &Store) -> anyhow::Result<()> {
    let locked = store.lock()?;
    let mut out = std::io::stdout().lock();
    let now = clock::now();
    let mut any = false;
    for entry in &locked.state.entries {
        match entry {
            Entry::Block {
                address,
                since,
                until,
                reason,
            } if *until > now => {
                writeln!(
                    out,
                    "blocked {address} since {} until {}: {reason}",
                    clock::format_utc(*since),
                    clock::format_utc(*until)
                )?;
                any = true;
            }
            Entry::Report {
                network,
                since,
                until,
                reason,
            } if *until > now => {
                writeln!(
                    out,
                    "not blocked {network} (reported {}, again after {}): {reason}",
                    clock::format_utc(*since),
                    clock::format_utc(*until)
                )?;
                any = true;
            }
            _ => {}
        }
    }
    if !any {
        writeln!(out, "No automatic blocks.")?;
    }
    Ok(())
}

fn block_by_hand(store: &Store, address: Ipv4Addr, reason: &str) -> anyhow::Result<()> {
    let network = Network::V4(address);
    if let Decision::Exempt(exemption) = rule::decide(&network, &Crawlers::default()) {
        bail!(
            "{address} is never blocked automatically: {exemption}. Use MADGRADES_BLOCKED_IPS if it must be"
        );
    }
    let now = clock::now();
    let mut locked = store.lock()?;
    if locked.state.blocked().contains(&address) {
        bail!("{address} is already blocked");
    }
    let until = now + state::BLOCK_SECONDS;
    locked.state.entries.push(Entry::Block {
        address,
        since: now,
        until,
        reason: reason.to_owned(),
    });
    locked.save()?;
    store.record(
        now,
        &format!(
            "blocked {address} until {}: {reason}",
            clock::format_utc(until)
        ),
    );
    Ok(())
}

fn release(store: &Store, addresses: &[Ipv4Addr], all: bool) -> anyhow::Result<()> {
    let now = clock::now();
    let mut locked = store.lock()?;
    let addresses: Vec<Ipv4Addr> = if all {
        locked.state.blocked().into_iter().collect()
    } else if addresses.is_empty() {
        bail!("name the addresses to release, or --all");
    } else {
        addresses.to_vec()
    };
    let mut released = Vec::new();
    for address in addresses {
        if locked.state.release(address, now) {
            released.push(address);
        } else {
            eprintln!("{address} isn't blocked");
        }
    }
    locked.save()?;
    for address in released {
        store.record(now, &format!("released {address} by hand"));
    }
    Ok(())
}
