//! api-v2's call rate summaries, read from its log. Every ten minutes
//! api-v2 (madgrades_api::limits in Madgrades/api.madgrades.com) logs a
//! header line, then one line for each of its ten busiest callers:
//!
//! ```text
//! 2026-12-18T13:45:09.845Z  INFO madgrades_api::limits: API calls since the last summary callers=600 calls=6625 rejected=202 minutes=10.0
//! 2026-12-18T13:45:09.845Z  INFO madgrades_api::limits: call rate caller=192.0.2.1 with site key 0190… calls=3568 rejected=202 per_minute=356.8
//! ```
//!
//! A caller without a token, or through the site, is its network: an IPv4
//! address, or an IPv6 address's /56. Callers that are an account or our
//! own checks (`account …`, `checks with site key …`) have no network and
//! are left out.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

use super::{clock, prefix::Prefix};

/// A caller's network as api-v2 counts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Network {
    /// One exact IPv4 address.
    V4(Ipv4Addr),
    /// The /56 starting at this IPv6 address: many addresses, maybe many
    /// subscribers.
    V6(Ipv6Addr),
}

impl Network {
    /// Parses api-v2's form: `192.0.2.1` or `2001:db8:1200::/56`.
    pub fn parse(text: &str) -> Option<Self> {
        match text.strip_suffix("/56") {
            Some(v6) => v6.parse().ok().map(Self::V6),
            None => text.parse().ok().map(Self::V4),
        }
    }

    pub fn range(&self) -> Prefix {
        match self {
            Self::V4(address) => Prefix::single(IpAddr::V4(*address)),
            Self::V6(address) => Prefix::v6_56(*address),
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V4(address) => write!(f, "{address}"),
            Self::V6(address) => write!(f, "{address}/56"),
        }
    }
}

/// A network's calls in one summary, over all of its buckets (through the
/// site, without a token, signing in, MCP).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Calls {
    pub total: u64,
    pub rejected: u64,
    pub per_minute: f64,
}

/// One summary: when api-v2 logged it, and its busiest networks' calls.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub at: i64,
    pub networks: BTreeMap<Network, Calls>,
}

const HEADER: &str = "API calls since the last summary";
const CALL_RATE: &str = "call rate caller=";

/// The summaries in `docker compose logs api-v2` output, oldest first.
/// Lines are grouped by container (the `api-v2-1  | ` prefix), since two
/// containers log side by side during a rollout. Lines that aren't a
/// summary's are skipped, and so is a call rate line with no header before
/// it, such as at the start of the read.
pub fn parse(log: &str) -> Vec<Summary> {
    let mut open: HashMap<String, usize> = HashMap::new();
    let mut summaries: Vec<Summary> = Vec::new();
    for raw in log.lines() {
        let line = strip_ansi(raw);
        let (container, entry) = match line.split_once(" | ") {
            Some((container, entry)) => (container.trim(), entry.trim()),
            None => ("", line.trim()),
        };
        if entry.contains(HEADER) {
            let Some(at) = entry.split_whitespace().next().and_then(clock::parse_utc) else {
                open.remove(container);
                continue;
            };
            open.insert(container.to_owned(), summaries.len());
            summaries.push(Summary {
                at,
                networks: BTreeMap::new(),
            });
        } else if let Some((network, calls)) = call_rate(entry)
            && let Some(&index) = open.get(container)
            && let Some(summary) = summaries.get_mut(index)
        {
            let total = summary.networks.entry(network).or_default();
            total.total += calls.total;
            total.rejected += calls.rejected;
            total.per_minute += calls.per_minute;
        }
    }
    summaries.sort_by_key(|summary| summary.at);
    summaries
}

/// The network and calls of a `call rate` line, if its caller has a
/// network.
fn call_rate(entry: &str) -> Option<(Network, Calls)> {
    let (_, rest) = entry.split_once(CALL_RATE)?;
    let (caller, fields) = rest.split_once(" calls=")?;
    let network = Network::parse(caller.split_whitespace().next()?)?;
    let mut calls = Calls::default();
    let fields = format!("calls={fields}");
    for field in fields.split_whitespace() {
        match field.split_once('=') {
            Some(("calls", value)) => calls.total = value.parse().ok()?,
            Some(("rejected", value)) => calls.rejected = value.parse().ok()?,
            Some(("per_minute", value)) => calls.per_minute = value.parse().ok()?,
            _ => {}
        }
    }
    Some((network, calls))
}

/// `line` without the terminal colour codes api-v2's log has
/// (`ESC [ … m`).
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines as `docker compose logs api-v2` prints them, colour codes and
    /// all, with documentation addresses.
    const LOG: &str = "\
api-v2-27  | \u{1b}[2m2026-12-18T13:45:09.844808Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mmadgrades_api::limits\u{1b}[0m\u{1b}[2m:\u{1b}[0m API calls since the last summary \u{1b}[3mcallers\u{1b}[0m\u{1b}[2m=\u{1b}[0m600 calls=6625 rejected=202 minutes=10.0
api-v2-27  | \u{1b}[2m2026-12-18T13:45:09.844811Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mmadgrades_api::limits\u{1b}[0m\u{1b}[2m:\u{1b}[0m call rate \u{1b}[3mcaller\u{1b}[0m\u{1b}[2m=\u{1b}[0m192.0.2.1 with site key 01a25611-7bf5-77fe-8089-e87d9d0cc6b9 \u{1b}[3mcalls\u{1b}[0m\u{1b}[2m=\u{1b}[0m3568 \u{1b}[3mrejected\u{1b}[0m\u{1b}[2m=\u{1b}[0m202 \u{1b}[3mper_minute\u{1b}[0m\u{1b}[2m=\u{1b}[0m356.8
api-v2-27  | 2026-12-18T13:45:09.844813Z  INFO madgrades_api::limits: call rate caller=192.0.2.1 without a token calls=100 rejected=3 per_minute=10
api-v2-27  | 2026-12-18T13:45:09.844815Z  INFO madgrades_api::limits: call rate caller=2001:db8:1200::/56 with site key 01a25611-7bf5-77fe-8089-e87d9d0cc6b9 calls=434 rejected=0 per_minute=43.4
api-v2-27  | 2026-12-18T13:45:09.844817Z  INFO madgrades_api::limits: call rate caller=account 01a25611-7bf5-77fe-8089-e87d9d0cc6b9 calls=900 rejected=9 per_minute=90
api-v2-27  | 2026-12-18T13:45:09.844819Z  INFO madgrades_api::limits: call rate caller=checks with site key 01a25611-7bf5-77fe-8089-e87d9d0cc6b9 calls=50 rejected=1 per_minute=5
api-v2-27  | 2026-12-18T13:45:10.000000Z  INFO tower_http::trace: GET /healthz 200
";

    #[test]
    fn reads_a_summary_and_sums_each_networks_buckets() {
        let summaries = parse(LOG);
        assert_eq!(summaries.len(), 1);
        let summary = &summaries[0];
        assert_eq!(
            summary.at,
            clock::parse_utc("2026-12-18T13:45:09Z").unwrap()
        );
        let v4 = Network::parse("192.0.2.1").unwrap();
        let v6 = Network::parse("2001:db8:1200::/56").unwrap();
        assert_eq!(
            summary.networks.get(&v4),
            Some(&Calls {
                total: 3668,
                rejected: 205,
                per_minute: 366.8
            })
        );
        assert_eq!(
            summary.networks.get(&v6).map(|calls| calls.total),
            Some(434)
        );
        // Accounts and our checks have no network.
        assert_eq!(summary.networks.len(), 2);
    }

    #[test]
    fn keeps_each_containers_summaries_apart() {
        let log = "\
api-v2-1  | 2026-12-18T13:45:00Z  INFO madgrades_api::limits: API calls since the last summary callers=1 calls=5 rejected=0 minutes=10.0
api-v2-2  | 2026-12-18T13:47:00Z  INFO madgrades_api::limits: API calls since the last summary callers=1 calls=7 rejected=0 minutes=10.0
api-v2-1  | 2026-12-18T13:45:00Z  INFO madgrades_api::limits: call rate caller=192.0.2.1 without a token calls=5 rejected=0 per_minute=0.5
api-v2-2  | 2026-12-18T13:47:00Z  INFO madgrades_api::limits: call rate caller=192.0.2.2 without a token calls=7 rejected=0 per_minute=0.7
";
        let summaries = parse(log);
        assert_eq!(summaries.len(), 2);
        assert_eq!(
            summaries[0].networks.keys().collect::<Vec<_>>(),
            [&Network::parse("192.0.2.1").unwrap()]
        );
        assert_eq!(
            summaries[1].networks.keys().collect::<Vec<_>>(),
            [&Network::parse("192.0.2.2").unwrap()]
        );
    }

    #[test]
    fn skips_call_rates_without_a_header() {
        let log = "api-v2-1  | 2026-12-18T13:45:00Z  INFO madgrades_api::limits: call rate caller=192.0.2.1 without a token calls=5 rejected=1 per_minute=0.5\n";
        assert_eq!(parse(log), []);
    }

    #[test]
    fn shows_networks_as_api_v2_does() {
        for text in ["192.0.2.1", "2001:db8:1200::/56"] {
            assert_eq!(Network::parse(text).unwrap().to_string(), text);
        }
        assert_eq!(Network::parse("account"), None);
        assert_eq!(Network::parse("2001:db8::1"), None);
    }
}
