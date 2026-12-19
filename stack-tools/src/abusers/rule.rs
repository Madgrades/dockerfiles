//! The detection rule: which networks kept being refused by api-v2's rate
//! limits for long enough that they are no ordinary visitor, and what to
//! do about each. Pure: the caller reads the summaries and applies the
//! decisions.
//!
//! A network is an offender when, in each of the latest [`WINDOWS`]
//! summaries in a row, it made at least [`MIN_PER_MINUTE`] calls a minute
//! and api-v2 refused at least [`MIN_REFUSED_SHARE`] of them. The busiest ordinary
//! visitors reach about 250 a minute without being refused, and a campus
//! network reached 190 to 440 a minute with refusals for half an hour; the
//! client this was built for made 400 to 670 a minute, with refusals, for
//! 14 hours, 4% to 60% of them refused in each summary.

use std::{fmt::Write, net::Ipv4Addr};

use super::{
    clock,
    exempt::{self, Crawlers, Exemption},
    summary::{Calls, Network, Summary},
};

/// How many summaries in a row (ten minutes each) a network must be
/// refused in.
pub const WINDOWS: usize = 3;
/// The fewest calls a minute, over all of a network's buckets, in each.
pub const MIN_PER_MINUTE: f64 = 200.0;
/// The smallest share of those calls refused, in each, so one refusal in a
/// tight bucket (signing in, MCP) doesn't make a busy shared address an
/// offender.
pub const MIN_REFUSED_SHARE: f64 = 0.02;
/// The latest summary must be at most this old, and each one at most this
/// long after the one before (a rollout's new api-v2 logs its first summary
/// ten minutes after it starts), so the summaries are the latest and in a
/// row.
pub const MAX_GAP_SECONDS: i64 = 15 * 60;
/// How long each summary covers (api-v2's SUMMARY_INTERVAL).
pub const SUMMARY_SECONDS: i64 = 10 * 60;
/// How far back the log is read: enough for [`WINDOWS`] summaries.
pub const LOOKBACK_MINUTES: u32 = 35;

/// A network that kept being refused, and its summaries, oldest first.
#[derive(Clone, Debug, PartialEq)]
pub struct Offender {
    pub network: Network,
    pub windows: Vec<(i64, Calls)>,
}

impl Offender {
    /// Its summaries, for the log: `<time> <calls>/min <refused> refused`.
    pub fn evidence(&self) -> String {
        let mut text = format!(
            "{} summaries in a row at {MIN_PER_MINUTE} or more calls a minute, {}% or more refused:",
            self.windows.len(),
            MIN_REFUSED_SHARE * 100.0
        );
        for (at, calls) in &self.windows {
            let _ = write!(
                text,
                " {} {:.1}/min {} of {} refused;",
                clock::format_utc(*at),
                calls.per_minute,
                calls.rejected,
                calls.total
            );
        }
        text.pop();
        text
    }
}

/// The offenders in `summaries` (oldest first) at `now`. `counts_after`
/// gives, for a network, the time its summaries start counting again,
/// such as after its block was lifted by hand; none counts for it at or
/// before then.
pub fn offenders(
    summaries: &[Summary],
    now: i64,
    counts_after: impl Fn(&Network) -> Option<i64>,
) -> Vec<Offender> {
    let Some(start) = summaries.len().checked_sub(WINDOWS) else {
        return Vec::new();
    };
    let latest = &summaries[start..];
    let in_a_row = latest
        .windows(2)
        .all(|pair| pair[1].at - pair[0].at <= MAX_GAP_SECONDS);
    let fresh = latest
        .last()
        .is_some_and(|last| now - last.at <= MAX_GAP_SECONDS);
    if !in_a_row || !fresh {
        return Vec::new();
    }
    let Some(last) = latest.last() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for network in last.networks.keys() {
        let after = counts_after(network).unwrap_or(i64::MIN);
        let windows: Option<Vec<(i64, Calls)>> = latest
            .iter()
            .map(|summary| {
                let calls = summary.networks.get(network)?;
                let refused = calls.per_minute >= MIN_PER_MINUTE && refused_enough(calls);
                (refused && summary.at > after).then_some((summary.at, *calls))
            })
            .collect();
        if let Some(windows) = windows {
            found.push(Offender {
                network: *network,
                windows,
            });
        }
    }
    found
}

/// Whether at least [`MIN_REFUSED_SHARE`] of `calls` were refused (and
/// at least one).
fn refused_enough(calls: &Calls) -> bool {
    #[expect(clippy::cast_precision_loss, reason = "a share, far below 2^52 calls")]
    let (rejected, total) = (calls.rejected as f64, calls.total as f64);
    calls.rejected > 0 && rejected >= MIN_REFUSED_SHARE * total
}

/// Whether `calls` are an offender's rate, refusals aside: a blocked
/// address still showing it got past the block.
pub fn busy(calls: &Calls) -> bool {
    calls.per_minute >= MIN_PER_MINUTE
}

/// What to do about an offender.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Block this one exact address.
    Block(Ipv4Addr),
    /// An IPv6 /56 may be many subscribers, and api-v2 doesn't log the exact
    /// address, so it is only reported.
    ReportRange,
    /// Never blocked, for this reason; reported.
    Exempt(Exemption),
}

pub fn decide(network: &Network, crawlers: &Crawlers) -> Decision {
    if let Some(exemption) = exempt::exemption(&network.range(), crawlers) {
        return Decision::Exempt(exemption);
    }
    match network {
        Network::V4(address) => Decision::Block(*address),
        Network::V6(_) => Decision::ReportRange,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::abusers::prefix::Prefix;

    const START: i64 = 1_797_600_909;
    const TEN_MINUTES: i64 = 600;

    fn network(text: &str) -> Network {
        Network::parse(text).unwrap()
    }

    fn calls(per_minute: f64, rejected: u64) -> Calls {
        Calls {
            total: 1000,
            rejected,
            per_minute,
        }
    }

    /// Summaries ten minutes apart, each with these networks' calls.
    fn summaries(each: &[&[(&str, Calls)]]) -> Vec<Summary> {
        each.iter()
            .zip(0..)
            .map(|(networks, index)| Summary {
                at: START + index * TEN_MINUTES,
                networks: networks
                    .iter()
                    .map(|(text, calls)| (network(text), *calls))
                    .collect::<BTreeMap<_, _>>(),
            })
            .collect()
    }

    fn now_after(summaries: &[Summary]) -> i64 {
        summaries.last().unwrap().at + 30
    }

    fn found(summaries: &[Summary]) -> Vec<String> {
        offenders(summaries, now_after(summaries), |_| None)
            .iter()
            .map(|offender| offender.network.to_string())
            .collect()
    }

    #[test]
    fn three_refused_windows_in_a_row_make_an_offender() {
        let hot = ("192.0.2.1", calls(500.0, 600));
        let s = summaries(&[&[hot], &[hot], &[hot]]);
        assert_eq!(found(&s), ["192.0.2.1"]);
        let offender = &offenders(&s, now_after(&s), |_| None)[0];
        assert_eq!(offender.windows.len(), 3);
        assert!(offender.evidence().starts_with("3 summaries in a row"));
    }

    #[test]
    fn two_windows_are_not_enough() {
        let hot = ("192.0.2.1", calls(500.0, 600));
        let quiet = ("192.0.2.1", calls(500.0, 0));
        assert_eq!(found(&summaries(&[&[hot], &[hot]])), Vec::<String>::new());
        assert_eq!(
            found(&summaries(&[&[quiet], &[hot], &[hot]])),
            Vec::<String>::new()
        );
        assert_eq!(
            found(&summaries(&[&[hot], &[quiet], &[hot]])),
            Vec::<String>::new()
        );
        assert_eq!(
            found(&summaries(&[&[hot], &[hot], &[]])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_busy_visitor_who_is_never_refused_is_no_offender() {
        let busy = ("192.0.2.1", calls(900.0, 0));
        assert_eq!(
            found(&summaries(&[&[busy], &[busy], &[busy]])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_slow_caller_refused_now_and_then_is_no_offender() {
        let slow = ("192.0.2.1", calls(MIN_PER_MINUTE - 0.1, 500));
        let hot = ("192.0.2.1", calls(MIN_PER_MINUTE, 500));
        assert_eq!(
            found(&summaries(&[&[slow], &[slow], &[slow]])),
            Vec::<String>::new()
        );
        assert_eq!(
            found(&summaries(&[&[hot], &[slow], &[hot]])),
            Vec::<String>::new()
        );
        assert_eq!(found(&summaries(&[&[hot], &[hot], &[hot]])), ["192.0.2.1"]);
    }

    #[test]
    fn a_few_refusals_among_many_calls_are_not_enough() {
        let few = ("192.0.2.1", calls(500.0, 19));
        let enough = ("192.0.2.1", calls(500.0, 20));
        assert_eq!(
            found(&summaries(&[&[few], &[enough], &[enough]])),
            Vec::<String>::new()
        );
        assert_eq!(
            found(&summaries(&[&[enough], &[enough], &[enough]])),
            ["192.0.2.1"]
        );
    }

    #[test]
    fn only_the_latest_windows_count() {
        let hot = ("192.0.2.1", calls(500.0, 600));
        let s = summaries(&[&[hot], &[hot], &[hot], &[]]);
        assert_eq!(found(&s), Vec::<String>::new());
    }

    #[test]
    fn stale_or_gapped_summaries_are_not_in_a_row() {
        let hot = ("192.0.2.1", calls(500.0, 600));
        let s = summaries(&[&[hot], &[hot], &[hot]]);
        let later = now_after(&s) + MAX_GAP_SECONDS;
        assert_eq!(offenders(&s, later, |_| None), []);
        let mut gapped = s.clone();
        gapped[2].at += MAX_GAP_SECONDS;
        assert_eq!(offenders(&gapped, gapped[2].at, |_| None), []);
    }

    #[test]
    fn summaries_before_a_release_dont_count() {
        let hot = ("192.0.2.1", calls(500.0, 600));
        let s = summaries(&[&[hot], &[hot], &[hot]]);
        let released = s[1].at;
        let found = offenders(&s, now_after(&s), |n| {
            (*n == network("192.0.2.1")).then_some(released)
        });
        assert_eq!(found, []);
    }

    #[test]
    fn blocks_an_ipv4_address_and_only_reports_an_ipv6_range() {
        let crawlers = Crawlers::known(vec![(
            "Googlebot",
            Some(vec![Prefix::parse("192.0.2.128/25").unwrap()]),
        )]);
        assert_eq!(
            decide(&network("192.0.2.1"), &crawlers),
            Decision::Block("192.0.2.1".parse().unwrap())
        );
        assert_eq!(
            decide(&network("2001:db8:1200::/56"), &crawlers),
            Decision::ReportRange
        );
        assert!(matches!(
            decide(&network("192.0.2.200"), &crawlers),
            Decision::Exempt(Exemption::Crawler { .. })
        ));
        assert!(matches!(
            decide(&network("128.104.0.7"), &crawlers),
            Decision::Exempt(Exemption::UwMadison(_))
        ));
        assert!(matches!(
            decide(&network("2607:f388:1000::/56"), &crawlers),
            Decision::Exempt(Exemption::UwMadison(_))
        ));
    }
}
