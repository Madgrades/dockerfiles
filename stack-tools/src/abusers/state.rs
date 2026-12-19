//! The detector's state, one entry a line in `state.tsv` in its folder (a
//! volume Caddy mounts too), and the Caddyfile piece it writes from it,
//! `auto-blocked.caddy`, which caddy/Caddyfile imports. Caddy's `--watch`
//! re-reads imported files, so a block applies within a few seconds
//! without restarting Caddy.

use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs::File,
    io::Write as _,
    net::Ipv4Addr,
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};

use super::{clock, summary::Network};

/// How long a block, or a report about a network that isn't blocked,
/// lasts. A report is made once in that time.
pub const BLOCK_SECONDS: i64 = 24 * 60 * 60;
/// How long a release by hand is remembered: past the log the detector
/// reads, so the summaries that led to the block don't block it again.
pub const RELEASE_SECONDS: i64 = 60 * 60;

pub const STATE_FILE: &str = "state.tsv";
pub const CADDY_FILE: &str = "auto-blocked.caddy";
pub const HISTORY_FILE: &str = "history.log";
const LOCK_FILE: &str = ".lock";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// Caddy answers this address with 403 until `until`.
    Block {
        address: Ipv4Addr,
        since: i64,
        until: i64,
        reason: String,
    },
    /// A network that met the rule but isn't blocked (an IPv6 range, or an
    /// exempt one), reported once until `until`.
    Report {
        network: Network,
        since: i64,
        until: i64,
        reason: String,
    },
    /// A block lifted by hand at `at`: summaries before then don't count
    /// for the address.
    Release { address: Ipv4Addr, at: i64 },
}

impl Entry {
    fn ends(&self) -> i64 {
        match self {
            Self::Block { until, .. } | Self::Report { until, .. } => *until,
            Self::Release { at, .. } => at + RELEASE_SECONDS,
        }
    }

    fn parse(line: &str) -> anyhow::Result<Self> {
        let fields: Vec<&str> = line.split('\t').collect();
        let time =
            |text: &str| clock::parse_utc(text).with_context(|| format!("bad time {text:?}"));
        Ok(match fields.as_slice() {
            ["block", address, since, until, reason] => Self::Block {
                address: address.parse()?,
                since: time(since)?,
                until: time(until)?,
                reason: (*reason).to_owned(),
            },
            ["report", network, since, until, reason] => Self::Report {
                network: Network::parse(network)
                    .with_context(|| format!("bad network {network:?}"))?,
                since: time(since)?,
                until: time(until)?,
                reason: (*reason).to_owned(),
            },
            ["release", address, at] => Self::Release {
                address: address.parse()?,
                at: time(at)?,
            },
            _ => bail!("not an entry: {line:?}"),
        })
    }

    fn line(&self) -> String {
        let clean = |text: &str| text.replace(['\t', '\n', '\r'], " ");
        match self {
            Self::Block {
                address,
                since,
                until,
                reason,
            } => format!(
                "block\t{address}\t{}\t{}\t{}",
                clock::format_utc(*since),
                clock::format_utc(*until),
                clean(reason)
            ),
            Self::Report {
                network,
                since,
                until,
                reason,
            } => format!(
                "report\t{network}\t{}\t{}\t{}",
                clock::format_utc(*since),
                clock::format_utc(*until),
                clean(reason)
            ),
            Self::Release { address, at } => {
                format!("release\t{address}\t{}", clock::format_utc(*at))
            }
        }
    }
}

/// Every entry, in the order they were made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub entries: Vec<Entry>,
}

impl State {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let entries = text
            .lines()
            .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
            .map(Entry::parse)
            .collect::<anyhow::Result<_>>()?;
        Ok(Self { entries })
    }

    pub fn text(&self) -> String {
        let mut text = String::from(
            "# The abuse detector's blocks, reports and releases (madgrades-stack abusers).\n",
        );
        for entry in &self.entries {
            text.push_str(&entry.line());
            text.push('\n');
        }
        text
    }

    /// Drops the entries that have ended by `now`, and returns them.
    pub fn expire(&mut self, now: i64) -> Vec<Entry> {
        let (ended, kept) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(|entry| entry.ends() <= now);
        self.entries = kept;
        ended
    }

    pub fn blocked(&self) -> BTreeSet<Ipv4Addr> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Block { address, .. } => Some(*address),
                _ => None,
            })
            .collect()
    }

    /// Whether `network` is blocked or was reported, so nothing new is done
    /// about it.
    pub fn handled(&self, network: &Network) -> bool {
        self.entries.iter().any(|entry| match entry {
            Entry::Block { address, .. } => Network::V4(*address) == *network,
            Entry::Report { network: n, .. } => n == network,
            Entry::Release { .. } => false,
        })
    }

    /// When the block on `address` started, if it is blocked.
    pub fn blocked_since(&self, address: Ipv4Addr) -> Option<i64> {
        self.entries.iter().find_map(|entry| match entry {
            Entry::Block {
                address: a, since, ..
            } if *a == address => Some(*since),
            _ => None,
        })
    }

    /// Whether `network` was reported and the report hasn't ended.
    pub fn reported(&self, network: &Network) -> bool {
        self.entries
            .iter()
            .any(|entry| matches!(entry, Entry::Report { network: n, .. } if n == network))
    }

    /// When `network`'s summaries count again, after a release.
    pub fn released_at(&self, network: &Network) -> Option<i64> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Release { address, at } if Network::V4(*address) == *network => Some(*at),
                _ => None,
            })
            .max()
    }

    /// Lifts the block on `address`, if any, and remembers the release.
    pub fn release(&mut self, address: Ipv4Addr, now: i64) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|entry| !matches!(entry, Entry::Block { address: a, .. } if *a == address));
        let released = self.entries.len() < before;
        if released {
            self.entries.push(Entry::Release { address, at: now });
        }
        released
    }

    /// The Caddyfile piece that marks requests from blocked addresses:
    /// `vars.visitor_ip` is the visitor's address, which caddy/Caddyfile
    /// sets before importing it. Each block carries its end, which Caddy
    /// checks itself, so a block ends on time even when the detector has
    /// stopped. Only addresses Rust parsed go in, so the piece always
    /// parses, and with none blocked it is only comments.
    pub fn caddy(&self) -> String {
        let mut text = String::from(
            "# Written by madgrades-stack abusers (stack-tools/src/abusers.rs) from state.tsv;\n\
             # changes here are overwritten. caddy/Caddyfile imports it.\n",
        );
        let blocks = self.entries.iter().filter_map(|entry| match entry {
            Entry::Block { address, until, .. } => Some((address, until)),
            _ => None,
        });
        for (index, (address, until)) in blocks.enumerate() {
            let _ = write!(
                text,
                "@auto_blocked_{index} {{\n\
                 \tvars {{vars.visitor_ip}} {address}\n\
                 \texpression `int({{time.now.unix}}) < {until}`\n\
                 }}\n\
                 vars @auto_blocked_{index} auto_blocked yes\n"
            );
        }
        text
    }
}

/// The detector's folder, with its state, the Caddyfile piece and the
/// history of everything it did.
pub struct Store {
    dir: PathBuf,
}

/// The store, locked for one read, change and write, so the watcher and a
/// command run by hand never undo each other's change.
pub struct Locked<'a> {
    store: &'a Store,
    _lock: File,
    pub state: State,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn lock(&self) -> anyhow::Result<Locked<'_>> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("could not create {}", self.dir.display()))?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(LOCK_FILE))
            .context("could not open the lock file")?;
        lock.lock().context("could not lock the state")?;
        let path = self.dir.join(STATE_FILE);
        let state = match std::fs::read_to_string(&path) {
            Ok(text) => {
                State::parse(&text).with_context(|| format!("{} doesn't parse", path.display()))?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", path.display()));
            }
        };
        Ok(Locked {
            store: self,
            _lock: lock,
            state,
        })
    }

    /// Appends `line` to the history, stamped with `now`, and logs it.
    pub fn record(&self, now: i64, line: &str) {
        let line = format!("{} {line}", clock::format_utc(now));
        eprintln!("{line}");
        let appended = File::options()
            .create(true)
            .append(true)
            .open(self.dir.join(HISTORY_FILE))
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(error) = appended {
            eprintln!("could not add to the history: {error}");
        }
    }
}

impl Locked<'_> {
    /// Writes the state and, when it changed, the Caddyfile piece, each to a
    /// temporary file renamed into place, so Caddy never reads half of one.
    pub fn save(&self) -> anyhow::Result<()> {
        let dir = &self.store.dir;
        replace(&dir.join(STATE_FILE), &self.state.text())?;
        let caddy = self.state.caddy();
        let path = dir.join(CADDY_FILE);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(caddy.as_str()) {
            replace(&path, &caddy)?;
        }
        Ok(())
    }
}

/// Writes `text` to `path` through a temporary file beside it, whose name
/// Caddy's import (`*.caddy`) doesn't match.
fn replace(path: &Path, text: &str) -> anyhow::Result<()> {
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, text)
        .with_context(|| format!("could not write {}", temporary.display()))?;
    std::fs::rename(&temporary, path)
        .with_context(|| format!("could not replace {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_797_600_909;

    fn block(address: &str, since: i64) -> Entry {
        Entry::Block {
            address: address.parse().unwrap(),
            since,
            until: since + BLOCK_SECONDS,
            reason: "too many\tcalls".to_owned(),
        }
    }

    #[test]
    fn reads_back_what_it_writes() {
        let state = State {
            entries: vec![
                block("192.0.2.1", NOW),
                Entry::Report {
                    network: Network::parse("2001:db8:1200::/56").unwrap(),
                    since: NOW,
                    until: NOW + BLOCK_SECONDS,
                    reason: "an IPv6 range".to_owned(),
                },
                Entry::Release {
                    address: "192.0.2.9".parse().unwrap(),
                    at: NOW,
                },
            ],
        };
        let mut expected = state.clone();
        if let Entry::Block { reason, .. } = &mut expected.entries[0] {
            *reason = "too many calls".to_owned();
        }
        assert_eq!(State::parse(&state.text()).unwrap(), expected);
    }

    #[test]
    fn refuses_a_damaged_state() {
        assert!(
            State::parse("block\tnot-an-address\t2026-12-18T00:00:00Z\t2026-12-19T00:00:00Z\tx")
                .is_err()
        );
        assert!(
            State::parse("block\t2001:db8::1\t2026-12-18T00:00:00Z\t2026-12-19T00:00:00Z\tx")
                .is_err()
        );
        assert!(State::parse("something else").is_err());
    }

    #[test]
    fn blocks_end_after_a_day() {
        let mut state = State {
            entries: vec![
                block("192.0.2.1", NOW),
                block("192.0.2.2", NOW - BLOCK_SECONDS),
            ],
        };
        let ended = state.expire(NOW);
        assert_eq!(ended, [block("192.0.2.2", NOW - BLOCK_SECONDS)]);
        assert_eq!(
            state.blocked().into_iter().collect::<Vec<_>>(),
            ["192.0.2.1".parse::<Ipv4Addr>().unwrap()]
        );
        assert_eq!(state.expire(NOW + BLOCK_SECONDS).len(), 1);
        assert!(state.blocked().is_empty());
    }

    #[test]
    fn a_release_lifts_the_block_and_is_remembered_for_an_hour() {
        let address: Ipv4Addr = "192.0.2.1".parse().unwrap();
        let mut state = State {
            entries: vec![block("192.0.2.1", NOW)],
        };
        assert!(state.release(address, NOW + 5));
        assert!(!state.release(address, NOW + 6));
        assert!(state.blocked().is_empty());
        assert!(!state.handled(&Network::V4(address)));
        assert_eq!(state.released_at(&Network::V4(address)), Some(NOW + 5));
        state.expire(NOW + 5 + RELEASE_SECONDS);
        assert_eq!(state.released_at(&Network::V4(address)), None);
    }

    #[test]
    fn the_caddy_piece_marks_each_blocked_address_until_its_end() {
        let state = State {
            entries: vec![block("192.0.2.9", NOW), block("192.0.2.1", NOW)],
        };
        let until = NOW + BLOCK_SECONDS;
        assert_eq!(
            state
                .caddy()
                .lines()
                .filter(|line| !line.starts_with('#'))
                .collect::<Vec<_>>(),
            [
                "@auto_blocked_0 {",
                "\tvars {vars.visitor_ip} 192.0.2.9",
                &format!("\texpression `int({{time.now.unix}}) < {until}`"),
                "}",
                "vars @auto_blocked_0 auto_blocked yes",
                "@auto_blocked_1 {",
                "\tvars {vars.visitor_ip} 192.0.2.1",
                &format!("\texpression `int({{time.now.unix}}) < {until}`"),
                "}",
                "vars @auto_blocked_1 auto_blocked yes",
            ]
        );
        let empty = State::default().caddy();
        assert!(empty.lines().all(|line| line.starts_with('#')), "{empty}");
    }

    #[test]
    fn saves_and_locks_in_its_folder() {
        let dir = std::env::temp_dir().join(format!("abusers-test-{}", std::process::id()));
        let store = Store::new(dir.clone());
        {
            let mut locked = store.lock().unwrap();
            locked.state.entries.push(block("192.0.2.1", NOW));
            locked.save().unwrap();
        }
        let again = store.lock().unwrap();
        assert_eq!(again.state.blocked().len(), 1);
        assert!(
            std::fs::read_to_string(dir.join(CADDY_FILE))
                .unwrap()
                .contains("192.0.2.1")
        );
        drop(again);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
