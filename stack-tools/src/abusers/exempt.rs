//! Networks the detector never blocks, whatever their call rate: UW-Madison,
//! where a whole campus, its residence halls and its VPN can share a few
//! addresses; our own and private networks; and the search engines'
//! verified crawlers.

use std::{
    fmt,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, bail};

use super::prefix::Prefix;

/// UW-Madison's networks: every prefix its AS59 (WISC-MADISON-AS) announces,
/// as RIPEstat's announced-prefixes for AS59 listed them on 2026-12-18,
/// each checked against ARIN's registration (RDAP). All are registered to
/// "University of Wisconsin Madison" (UWM-3) except 205.213.248.0/22, part
/// of WiscNet's 205.213.0.0/16, which AS59 announces. Campus wired and
/// wireless (eduroam, UWNet), the residence halls and the campus VPN get
/// their addresses from these. Refresh from
/// `https://stat.ripe.net/data/announced-prefixes/data.json?resource=AS59`
/// and `https://whois.arin.net/rest/org/UWM-3/nets`.
pub const UW_MADISON: &[&str] = &[
    "72.33.0.0/16",
    "128.104.0.0/16",
    "128.105.0.0/16",
    "144.92.0.0/16",
    "146.151.0.0/16",
    "192.12.220.0/24",
    "192.12.223.0/24",
    "192.12.224.0/24",
    "192.86.79.0/24",
    "198.51.246.0/24",
    "198.51.247.0/24",
    "198.51.254.0/24",
    "198.133.224.0/24",
    "198.133.225.0/24",
    "205.213.248.0/22",
    "2607:f388::/32",
];

/// Loopback, private, shared and link-local ranges, which include the
/// stack's own Docker networks: an address here is the stack, the host or
/// a proxy in front, never a visitor.
pub const LOCAL: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "::/128",
    "::1/128",
    "fc00::/7",
    "fe80::/10",
];

/// The search engines' own lists of their crawlers' addresses, which they
/// publish for exactly this check. User-triggered fetchers are left out:
/// they fetch for a person, not to index the site.
pub const CRAWLER_LISTS: &[(&str, &str)] = &[
    (
        "Googlebot",
        "https://developers.google.com/static/crawling/ipranges/common-crawlers.json",
    ),
    (
        "Google special crawlers",
        "https://developers.google.com/static/crawling/ipranges/special-crawlers.json",
    ),
    ("Bingbot", "https://www.bing.com/toolbox/bingbot.json"),
    (
        "Applebot",
        "https://search.developer.apple.com/applebot.json",
    ),
    ("DuckDuckBot", "https://duckduckgo.com/duckduckbot.json"),
];

/// Why a network is never blocked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exemption {
    UwMadison(Prefix),
    Local(Prefix),
    Crawler {
        name: &'static str,
        range: Prefix,
    },
    /// It may be a crawler: these lists couldn't be read, so it isn't
    /// blocked until they can.
    CrawlersUnknown(Vec<&'static str>),
}

impl fmt::Display for Exemption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UwMadison(range) => write!(f, "UW-Madison's network {range}"),
            Self::Local(range) => write!(f, "a local or private network {range}"),
            Self::Crawler { name, range } => write!(f, "{name}'s published range {range}"),
            Self::CrawlersUnknown(names) => {
                write!(f, "maybe a crawler: couldn't read {}", names.join(", "))
            }
        }
    }
}

/// The crawlers' ranges, one entry per list in [`CRAWLER_LISTS`]; `None`
/// for a list never read.
#[derive(Clone, Debug, Default)]
pub struct Crawlers {
    lists: Vec<(&'static str, Option<Vec<Prefix>>)>,
}

impl Crawlers {
    /// Crawler lists already read.
    #[cfg(test)]
    pub fn known(lists: Vec<(&'static str, Option<Vec<Prefix>>)>) -> Self {
        Self { lists }
    }

    /// Reads each list from the web, or, when that fails, from the copy
    /// saved in `dir` the last time it worked. Saves each list read.
    pub fn load(dir: &Path) -> Self {
        let lists = CRAWLER_LISTS
            .iter()
            .map(|(name, url)| (*name, load_list(dir, name, url)))
            .collect();
        Self { lists }
    }
}

impl Crawlers {
    /// Whether a list hasn't been read yet.
    pub fn missing(&self) -> bool {
        self.lists.iter().any(|(_, list)| list.is_none())
    }

    /// Tries the lists not read yet again.
    pub fn load_missing(&mut self, dir: &Path) {
        for (name, list) in &mut self.lists {
            if list.is_none()
                && let Some((_, url)) = CRAWLER_LISTS.iter().find(|(known, _)| known == name)
            {
                *list = load_list(dir, name, url);
            }
        }
    }
}

fn load_list(dir: &Path, name: &str, url: &str) -> Option<Vec<Prefix>> {
    let saved = dir.join(file_name(name));
    match fetch(url).and_then(|body| parse_list(&body).map(|ranges| (body, ranges))) {
        Ok((body, ranges)) => {
            if let Err(error) = save(&saved, &body) {
                eprintln!("could not save {name}'s list: {error:#}");
            }
            Some(ranges)
        }
        Err(error) => {
            eprintln!("could not fetch {name}'s list, using the saved copy: {error:#}");
            match std::fs::read_to_string(&saved)
                .map_err(anyhow::Error::from)
                .and_then(|body| parse_list(&body))
            {
                Ok(ranges) => Some(ranges),
                Err(error) => {
                    eprintln!("no usable saved copy of {name}'s list: {error:#}");
                    None
                }
            }
        }
    }
}

fn file_name(name: &str) -> PathBuf {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    PathBuf::from(format!("crawlers-{slug}.json"))
}

fn save(path: &Path, body: &str) -> anyhow::Result<()> {
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, body)?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

fn fetch(url: &str) -> anyhow::Result<String> {
    let out = Command::new("curl")
        .args(["-fsSL", "-m", "20", url])
        .output()
        .context("could not run curl")?;
    if !out.status.success() {
        bail!(
            "curl {url} failed: {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8(out.stdout)?)
}

/// The ranges in a crawler list: `{"prefixes": [{"ipv4Prefix": "…"},
/// {"ipv6Prefix": "…"}]}`, the shape Google, Bing, Apple and DuckDuckGo
/// share. An empty list counts as unreadable.
pub fn parse_list(body: &str) -> anyhow::Result<Vec<Prefix>> {
    let list: serde_json::Value = serde_json::from_str(body)?;
    let Some(prefixes) = list.get("prefixes").and_then(serde_json::Value::as_array) else {
        bail!("no prefixes");
    };
    let mut ranges = Vec::with_capacity(prefixes.len());
    for entry in prefixes {
        let text = entry
            .get("ipv4Prefix")
            .or_else(|| entry.get("ipv6Prefix"))
            .and_then(serde_json::Value::as_str)
            .with_context(|| format!("{entry} has no range"))?;
        ranges.push(Prefix::parse(text)?);
    }
    if ranges.is_empty() {
        bail!("the list is empty");
    }
    Ok(ranges)
}

/// Why `range` is never blocked, if it isn't. A range overlapping an exempt
/// one is exempt, so an IPv6 /56 that is partly UW-Madison's is too.
pub fn exemption(range: &Prefix, crawlers: &Crawlers) -> Option<Exemption> {
    if let Some(found) = first_overlap(range, UW_MADISON) {
        return Some(Exemption::UwMadison(found));
    }
    if let Some(found) = first_overlap(range, LOCAL) {
        return Some(Exemption::Local(found));
    }
    let mut unknown = Vec::new();
    for (name, list) in &crawlers.lists {
        match list {
            Some(ranges) => {
                if let Some(found) = ranges.iter().find(|crawler| crawler.overlaps(range)) {
                    return Some(Exemption::Crawler {
                        name,
                        range: *found,
                    });
                }
            }
            None => unknown.push(*name),
        }
    }
    if unknown.is_empty() {
        None
    } else {
        Some(Exemption::CrawlersUnknown(unknown))
    }
}

fn first_overlap(range: &Prefix, list: &[&str]) -> Option<Prefix> {
    list.iter()
        .filter_map(|text| Prefix::parse(text).ok())
        .find(|exempt| exempt.overlaps(range))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(text: &str) -> Prefix {
        Prefix::parse(text).unwrap()
    }

    fn no_crawlers() -> Crawlers {
        Crawlers::known(vec![("Googlebot", Some(vec![range("192.0.2.128/25")]))])
    }

    #[test]
    fn every_listed_range_parses() {
        for text in UW_MADISON.iter().chain(LOCAL) {
            assert!(Prefix::parse(text).is_ok(), "{text}");
        }
        assert_eq!(UW_MADISON.len(), 16);
    }

    #[test]
    fn never_blocks_uw_madison() {
        for text in [
            "128.104.1.1",
            "72.33.200.9",
            "144.92.0.1",
            "205.213.251.255",
            "2607:f388:1:2::/56",
        ] {
            let found = exemption(&range(text), &no_crawlers());
            assert!(
                matches!(found, Some(Exemption::UwMadison(_))),
                "{text}: {found:?}"
            );
        }
        // Next to it, but not it.
        assert_eq!(exemption(&range("205.213.247.1"), &no_crawlers()), None);
    }

    #[test]
    fn never_blocks_the_stack_or_private_networks() {
        for text in [
            "127.0.0.1",
            "172.18.0.5",
            "10.1.2.3",
            "192.168.1.1",
            "::1",
            "fd00::1",
        ] {
            let found = exemption(&range(text), &no_crawlers());
            assert!(
                matches!(found, Some(Exemption::Local(_))),
                "{text}: {found:?}"
            );
        }
    }

    #[test]
    fn never_blocks_a_listed_crawler() {
        let found = exemption(&range("192.0.2.200"), &no_crawlers());
        assert_eq!(
            found,
            Some(Exemption::Crawler {
                name: "Googlebot",
                range: range("192.0.2.128/25")
            })
        );
        assert_eq!(exemption(&range("192.0.2.1"), &no_crawlers()), None);
    }

    #[test]
    fn an_unread_crawler_list_holds_every_block_back() {
        let crawlers = Crawlers::known(vec![("Googlebot", Some(vec![])), ("Bingbot", None)]);
        assert_eq!(
            exemption(&range("192.0.2.1"), &crawlers),
            Some(Exemption::CrawlersUnknown(vec!["Bingbot"]))
        );
    }

    #[test]
    fn reads_the_crawler_lists_shape() {
        let body = r#"{"creationTime": "2026-12-18T15:55:35.000000", "prefixes": [
            {"ipv6Prefix": "2001:db8:4801:10::/64"}, {"ipv4Prefix": "192.0.2.0/27"}]}"#;
        assert_eq!(
            parse_list(body).unwrap(),
            [range("2001:db8:4801:10::/64"), range("192.0.2.0/27")]
        );
        assert!(parse_list(r#"{"prefixes": []}"#).is_err());
        assert!(parse_list("<html>").is_err());
    }
}
