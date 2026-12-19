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
use state::{Entry, State, Store};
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
        /// Only print what it would do: block nothing, alert nobody. It
        /// still saves the crawlers' lists it reads.
        #[arg(long)]
        dry_run: bool,
        /// Where to POST a message about each block and each offender that
        /// isn't blocked, such as an ntfy.sh topic.
        #[arg(long, env = "MADGRADES_ALERT_URL")]
        alert_url: Option<String>,
    },
    /// List the current blocks and reports, with when each ends and why.
    List,
    /// Block an IPv4 address for a day without recreating Caddy.
    /// UW-Madison's and local addresses are refused; the crawlers' lists
    /// aren't checked.
    Block {
        address: Ipv4Addr,
        /// How long the block lasts.
        #[arg(long, default_value_t = state::BLOCK_SECONDS)]
        seconds: i64,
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
        Action::Block {
            address,
            seconds,
            reason,
        } => block_by_hand(&store, address, seconds, &reason),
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
        match tick(compose, store, &mut crawlers, dry_run, alert_url) {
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

/// What one tick did: a line for the log and history, and the title of
/// the alert it gets, if any.
struct Event {
    alert: Option<&'static str>,
    line: String,
}

/// Ends the blocks and reports that are over, then reads the log once and
/// acts on each new offender, and on any blocked address still calling.
fn tick(
    compose: &Compose,
    store: &Store,
    crawlers: &mut Crawlers,
    dry_run: bool,
    alert_url: Option<&str>,
) -> anyhow::Result<()> {
    let now = clock::now();
    let report = |events: Vec<Event>| {
        for event in events {
            if dry_run {
                eprintln!("dry run: {}", event.line);
                continue;
            }
            store.record(now, &event.line);
            if let Some(title) = event.alert {
                alert::send_titled(alert_url, title, &event.line);
            }
        }
    };

    // First, and saved on its own, so blocks end on time even when the log
    // can't be read (Caddy also checks each block's end itself).
    report(expire(store, now, dry_run)?);

    if crawlers.missing() {
        crawlers.load_missing(store.dir());
    }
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

    let mut locked = store.lock()?;

    let mut events = past_block(&mut locked.state, &summaries, now);
    events.extend(act_on_offenders(
        &mut locked.state,
        &summaries,
        crawlers,
        now,
    ));
    // Saved before anything is reported, so an alert never names a block
    // that wasn't made.
    if !dry_run {
        locked.save()?;
    }
    drop(locked);
    report(events);
    Ok(())
}

/// Drops the blocks and reports that are over, and saves that at once.
fn expire(store: &Store, now: i64, dry_run: bool) -> anyhow::Result<Vec<Event>> {
    let mut events = Vec::new();
    let mut locked = store.lock()?;
    for ended in locked.state.expire(now) {
        let line = match ended {
            Entry::Block { address, .. } => format!("unblocked {address}: its day is over"),
            Entry::Report { network, .. } => format!("report on {network} is over"),
            Entry::Release { .. } => continue,
        };
        events.push(Event { alert: None, line });
    }
    if !dry_run && !events.is_empty() {
        locked.save()?;
    }
    Ok(events)
}

/// Reports, once a day, each blocked address that api-v2 still saw at an
/// offender's rate over a whole summary since its block. Caddy answers it
/// 403, so api-v2 sees it only if it got past the block, such as with the
/// check cookie, which passes an automatic block.
fn past_block(state: &mut State, summaries: &[summary::Summary], now: i64) -> Vec<Event> {
    let mut events = Vec::new();
    let Some(last) = summaries.last() else {
        return events;
    };
    if now - last.at > rule::MAX_GAP_SECONDS {
        return events;
    }
    for address in state.blocked() {
        let network = Network::V4(address);
        let whole_window_blocked = state
            .blocked_since(address)
            .is_some_and(|since| since < last.at - rule::SUMMARY_SECONDS);
        if let Some(calls) = last.networks.get(&network)
            && whole_window_blocked
            && rule::busy(calls)
            && !state.reported(&network)
        {
            let line = format!(
                "{address} is blocked but still made {:.1} calls a minute through api-v2 up to \
                 {}: it gets past the automatic block, likely with the check cookie. Add it to \
                 MADGRADES_BLOCKED_IPS, which nothing gets past",
                calls.per_minute,
                clock::format_utc(last.at)
            );
            state.entries.push(Entry::Report {
                network,
                since: now,
                until: now + state::BLOCK_SECONDS,
                reason: line.clone(),
            });
            events.push(Event {
                alert: Some(alert::ABUSER_PAST_BLOCK),
                line,
            });
        }
    }
    events
}

/// Blocks or reports each new offender in `summaries`.
fn act_on_offenders(
    state: &mut State,
    summaries: &[summary::Summary],
    crawlers: &Crawlers,
    now: i64,
) -> Vec<Event> {
    let mut events = Vec::new();
    let until = now + state::BLOCK_SECONDS;
    let offenders = rule::offenders(summaries, now, |network| state.released_at(network));
    for offender in offenders {
        let network = offender.network;
        if state.handled(&network) {
            continue;
        }
        let evidence = offender.evidence();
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
            // Not remembered: it is decided again once the lists are read.
            Decision::Exempt(exemption @ exempt::Exemption::CrawlersUnknown(_)) => {
                events.push(Event {
                    alert: None,
                    line: format!("not blocking {network} yet, {exemption}: {evidence}"),
                });
                continue;
            }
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
        state.entries.push(entry);
        events.push(Event {
            alert: Some(title),
            line,
        });
    }
    events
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

fn block_by_hand(
    store: &Store,
    address: Ipv4Addr,
    seconds: i64,
    reason: &str,
) -> anyhow::Result<()> {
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
    if seconds <= 0 {
        bail!("--seconds must be positive");
    }
    let until = now + seconds;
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use summary::{Calls, Summary};

    const NOW: i64 = 1_797_600_909;

    fn summaries(network: &str, per_minute: f64, rejected: u64) -> Vec<Summary> {
        (0..3)
            .map(|index| Summary {
                at: NOW - 30 - (2 - index) * rule::SUMMARY_SECONDS,
                networks: BTreeMap::from([(
                    Network::parse(network).unwrap(),
                    Calls {
                        total: 5000,
                        rejected,
                        per_minute,
                    },
                )]),
            })
            .collect()
    }

    fn crawlers() -> Crawlers {
        Crawlers::known(vec![(
            "Googlebot",
            Some(vec![prefix::Prefix::parse("192.0.2.128/25").unwrap()]),
        )])
    }

    #[test]
    fn blocks_an_offender_once_and_alerts() {
        let mut state = State::default();
        let s = summaries("192.0.2.1", 500.0, 600);
        let events = act_on_offenders(&mut state, &s, &crawlers(), NOW);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].alert, Some(alert::ABUSER_BLOCKED));
        assert!(state.blocked().contains(&"192.0.2.1".parse().unwrap()));
        assert!(act_on_offenders(&mut state, &s, &crawlers(), NOW + 60).is_empty());
    }

    #[test]
    fn reports_exempt_and_ipv6_offenders_without_blocking() {
        for network in ["128.104.0.9", "192.0.2.200", "2001:db8:1200::/56"] {
            let mut state = State::default();
            let events = act_on_offenders(
                &mut state,
                &summaries(network, 500.0, 600),
                &crawlers(),
                NOW,
            );
            assert_eq!(events.len(), 1, "{network}");
            assert_eq!(
                events[0].alert,
                Some(alert::ABUSER_NOT_BLOCKED),
                "{network}"
            );
            assert!(state.blocked().is_empty(), "{network}");
            assert!(
                state.reported(&Network::parse(network).unwrap()),
                "{network}"
            );
        }
    }

    #[test]
    fn an_unread_crawler_list_holds_back_without_remembering() {
        let mut state = State::default();
        let unread = Crawlers::known(vec![("Googlebot", None)]);
        let s = summaries("192.0.2.1", 500.0, 600);
        let events = act_on_offenders(&mut state, &s, &unread, NOW);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].alert, None);
        assert_eq!(state, State::default());
    }

    #[test]
    fn reports_a_blocked_address_api_v2_still_sees() {
        let mut state = State::default();
        let s = summaries("192.0.2.1", 500.0, 600);
        act_on_offenders(&mut state, &s, &crawlers(), NOW - 2 * rule::SUMMARY_SECONDS);
        let events = past_block(&mut state, &s, NOW);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].alert, Some(alert::ABUSER_PAST_BLOCK));
        assert!(past_block(&mut state, &s, NOW + 60).is_empty());
    }

    #[test]
    fn a_block_newer_than_the_summary_is_not_reported_as_passed() {
        let mut state = State::default();
        let s = summaries("192.0.2.1", 500.0, 600);
        act_on_offenders(&mut state, &s, &crawlers(), NOW);
        assert!(past_block(&mut state, &s, NOW).is_empty());
    }
}
