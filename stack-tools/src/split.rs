//! Which variant of madgrades.com a request gets during the v2 rollout:
//! classic (v1) or new (v2). Pure: the caller passes the request's headers
//! and a fresh visitor id, and turns the decision into a response
//! (`split/server.rs`). Neither site knows about the rollout; Caddy asks this
//! for each request and routes on the answer (caddy/Caddyfile).
//!
//! Paths only the new variant has get it whoever asks (`is_new_only_path`):
//! classic answers them with its app shell behind a 200, a soft 404.
//!
//! The bucket is SHA-256 of `<experiment>:<salt>:<visitor id>`, its first 8
//! bytes as a big-endian integer, mod 10000. The vectors in
//! `split/golden.json` pin it, so another implementation (api-v2, later) can
//! check it gets the same buckets.

pub mod server;

use std::fmt;

use anyhow::{bail, ensure};
use sha2::{Digest, Sha256};

/// The experiment's id, part of every bucket's hash.
pub const EXPERIMENT: &str = "v2_rollout";
/// The visitor id cookie: 32 lowercase hex characters, kept a year.
pub const VISITOR_COOKIE: &str = "mg_vid";
/// An explicit choice, `new` or `classic`, which beats the bucket.
pub const CHOICE_COOKIE: &str = "mg_variant";
/// The query parameter that sets or clears the choice.
pub const CHOICE_PARAM: &str = "variant";

const YEAR_SECONDS: u32 = 365 * 24 * 60 * 60;

/// First path segments of pages and files only the new variant has. Classic
/// routes `/`, `/courses/:uuid`, `/explore`, `/search`, `/about` and
/// `/toggle_dev` (v1/src/Routes.jsx in madgrades.com) and serves
/// `/assets/*`, `/ads.txt`, `/favicon.ico` and `/manifest.json`; anything
/// else gets its not-found page behind a 200. `/healthz` and `/readyz` stay
/// out: they are probes, not pages anyone links to. `/courses` is handled
/// in `is_new_only_path`, since classic has its UUID pages.
const NEW_ONLY_SECTIONS: &[&str] = &[
    "instructors",
    "subjects",
    "terms",
    "timeframe",
    "lang",
    "ai",
    "labs",
    "privacy",
    "shortlist",
    "whats-new",
    "flags",
    "suggest",
    "robots.txt",
    "sitemap.xml",
    "llms.txt",
];

/// Whole paths only the new variant has, under a folder classic lacks too.
const NEW_ONLY_PATHS: &[&str] = &["/.well-known/traffic-advice"];

/// Substrings of the user agents of search engines, link previews and AI
/// crawlers, lowercase. They get classic until new has everyone, so search
/// engines see one variant.
const CRAWLERS: &[&str] = &[
    "bot",
    "crawl",
    "spider",
    "slurp",
    "facebookexternalhit",
    "mediapartners-google",
    "google-inspectiontool",
    "googleother",
    "chatgpt-user",
    "claude-user",
    "perplexity-user",
    "whatsapp",
    "embedly",
    "bingpreview",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Classic,
    New,
}

impl Variant {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::New => "new",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "classic" => Some(Self::Classic),
            "new" => Some(Self::New),
            _ => None,
        }
    }
}

impl fmt::Display for Variant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The rollout's settings, from ROLLOUT_NEW_PERCENT, ROLLOUT_FORCE and
/// ROLLOUT_SALT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// The share that gets new, in hundredths of a percent (0 to 10000).
    new_basis_points: u16,
    /// Everyone without an explicit choice gets classic.
    force_classic: bool,
    salt: String,
}

impl Config {
    /// `percent` is a number from 0 to 100 with at most two decimals;
    /// `force` is empty or `classic`; `salt` is not empty.
    pub fn parse(percent: &str, force: &str, salt: &str) -> anyhow::Result<Self> {
        let force_classic = match force.trim() {
            "" => false,
            "classic" => true,
            other => bail!("ROLLOUT_FORCE is {other:?}; it must be empty or \"classic\""),
        };
        ensure!(!salt.trim().is_empty(), "ROLLOUT_SALT must not be empty");
        Ok(Self {
            new_basis_points: parse_percent(percent)?,
            force_classic,
            salt: salt.trim().to_owned(),
        })
    }

    pub fn new_basis_points(&self) -> u16 {
        self.new_basis_points
    }
}

/// "12.5" to 1250. Rejects anything but digits with at most one point and
/// two decimals, and values over 100.
fn parse_percent(text: &str) -> anyhow::Result<u16> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    ensure!(
        !whole.is_empty()
            && whole.len() <= 3
            && fraction.len() <= 2
            && digits(whole)
            && digits(fraction),
        "ROLLOUT_NEW_PERCENT is {text:?}; it must be a number from 0 to 100 with at most two decimals"
    );
    let whole: u16 = whole.parse()?;
    let fraction: u16 = format!("{fraction:0<2}").parse()?;
    let points = whole * 100 + fraction;
    ensure!(
        points <= 10_000,
        "ROLLOUT_NEW_PERCENT is {text}; it must be at most 100"
    );
    Ok(points)
}

/// The visitor's bucket, 0 to 9999, for an experiment.
pub fn bucket(experiment: &str, salt: &str, visitor: &str) -> u16 {
    let digest = Sha256::digest(format!("{experiment}:{salt}:{visitor}").as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    // Below 10000, so it fits.
    u16::try_from(u64::from_be_bytes(first) % 10_000).unwrap_or(0)
}

/// What Caddy forwards of the visitor's request.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// The path and query, as the visitor sent them.
    pub uri: &'a str,
    pub cookie: Option<&'a str>,
    pub user_agent: Option<&'a str>,
    pub accept: Option<&'a str>,
}

/// Why a request got its variant, for the access log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The `mg_variant` cookie.
    Choice,
    /// ROLLOUT_FORCE=classic.
    Forced,
    Crawler,
    /// The visitor's bucket against ROLLOUT_NEW_PERCENT.
    Bucket,
    /// Not a page request and no visitor id yet: classic, and no id is made,
    /// so parallel first requests can't each make a different one.
    NoVisitor,
    /// A path only the new variant has, served to every visitor and
    /// crawler. Left out of the rollout's comparisons, like choices and
    /// crawlers.
    V2Only,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Choice => "choice",
            Self::Forced => "forced",
            Self::Crawler => "crawler",
            Self::Bucket => "bucket",
            Self::NoVisitor => "no_visitor",
            Self::V2Only => "v2_only",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// `?variant=` was given: remember or clear the choice and load the same
    /// URL without the parameter.
    Redirect {
        location: String,
        set_cookie: String,
    },
    Serve(Serve),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Serve {
    pub variant: Variant,
    pub reason: Reason,
    /// The visitor's id, when there is one, for the access log.
    pub visitor: Option<String>,
    /// A new visitor id's cookie.
    pub set_cookie: Option<String>,
}

/// The decision for one request. `fresh_visitor` is a new random id, used
/// only when the visitor has none and this is a page request.
pub fn decide(config: &Config, request: &Request<'_>, fresh_visitor: &str) -> Decision {
    if let Some((choice, location)) = take_choice(request.uri) {
        let set_cookie = match choice {
            Some(variant) => format!(
                "{CHOICE_COOKIE}={variant}; Path=/; Max-Age={YEAR_SECONDS}; SameSite=Lax; Secure"
            ),
            None => format!("{CHOICE_COOKIE}=; Path=/; Max-Age=0; SameSite=Lax; Secure"),
        };
        return Decision::Redirect {
            location,
            set_cookie,
        };
    }
    let cookie = |name| request.cookie.and_then(|header| cookie_value(header, name));
    let visitor = cookie(VISITOR_COOKIE).filter(|id| is_visitor_id(id));
    let serve = |variant, reason, visitor: Option<&str>, set_cookie| {
        Decision::Serve(Serve {
            variant,
            reason,
            visitor: visitor.map(str::to_owned),
            set_cookie,
        })
    };
    // A page request without a valid id gets one whatever then decides its
    // variant, so its bucket is in place before a force or choice ends.
    // Crawlers get none.
    let crawler = is_crawler(request.user_agent);
    let (visitor, set_cookie) = match visitor {
        _ if crawler => (None, None),
        Some(id) => (Some(id), None),
        None if is_page(request.accept) => (
            Some(fresh_visitor),
            Some(format!(
                "{VISITOR_COOKIE}={fresh_visitor}; Path=/; Max-Age={YEAR_SECONDS}; SameSite=Lax; Secure; HttpOnly"
            )),
        ),
        None => (None, None),
    };
    // Classic would answer these with a soft 404, so even a classic choice
    // gets new. Forcing classic still sends everyone there: it is the
    // rollback, for when new itself is the problem.
    if !config.force_classic && is_new_only_path(request.uri) {
        return serve(Variant::New, Reason::V2Only, visitor, set_cookie);
    }
    if let Some(variant) = cookie(CHOICE_COOKIE).and_then(Variant::parse) {
        return serve(variant, Reason::Choice, visitor, set_cookie);
    }
    if config.force_classic {
        return serve(Variant::Classic, Reason::Forced, visitor, set_cookie);
    }
    if crawler {
        let variant = if config.new_basis_points >= 10_000 {
            Variant::New
        } else {
            Variant::Classic
        };
        return serve(variant, Reason::Crawler, None, None);
    }
    let Some(visitor) = visitor else {
        return serve(Variant::Classic, Reason::NoVisitor, None, None);
    };
    let variant = if bucket(EXPERIMENT, &config.salt, visitor) < config.new_basis_points {
        Variant::New
    } else {
        Variant::Classic
    };
    serve(variant, Reason::Bucket, Some(visitor), set_cookie)
}

/// With a `variant` parameter: the choice it makes (None clears it) and the
/// same URI without the parameter. An unknown value clears the choice too.
fn take_choice(uri: &str) -> Option<(Option<Variant>, String)> {
    let (path, query) = uri.split_once('?')?;
    let mut choice = None;
    let mut kept = Vec::new();
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == CHOICE_PARAM {
            choice = Some(Variant::parse(value));
        } else if !pair.is_empty() {
            kept.push(pair);
        }
    }
    let choice = choice?;
    let location = if kept.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", kept.join("&"))
    };
    Some((choice, location))
}

/// Whether classic has no route for this path (and query) and new does:
/// `NEW_ONLY_SECTIONS`, `NEW_ONLY_PATHS`, and `/courses/<segment>` where the
/// segment is not a UUID, or anything deeper under `/courses/`.
pub fn is_new_only_path(uri: &str) -> bool {
    let path = uri.split(['?', '#']).next().unwrap_or_default();
    if NEW_ONLY_PATHS.contains(&path) {
        return true;
    }
    let mut segments = path.trim_start_matches('/').split('/');
    let first = segments.next().unwrap_or_default();
    if first == "courses" {
        return match segments.collect::<Vec<_>>().as_slice() {
            [] | [""] | ["", ""] => false,
            // React Router matches a trailing slash too.
            [course] | [course, ""] => !is_uuid(course),
            _ => true,
        };
    }
    NEW_ONLY_SECTIONS.contains(&first)
}

/// A UUID in its 8-4-4-4-12 hex form, either case, as classic's course
/// URLs carry them.
fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn cookie_value<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|pair| {
        let (key, value) = pair.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}

/// 32 lowercase hex characters, the form `new_visitor_id` makes.
pub fn is_visitor_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_crawler(user_agent: Option<&str>) -> bool {
    let Some(agent) = user_agent else {
        return false;
    };
    let agent = agent.to_ascii_lowercase();
    CRAWLERS.iter().any(|name| agent.contains(name))
}

/// A browser loading a page, as opposed to a script, image or fetch.
fn is_page(accept: Option<&str>) -> bool {
    accept.is_some_and(|accept| accept.contains("text/html"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VISITOR: &str = "0123456789abcdef0123456789abcdef";
    const FRESH: &str = "ffffffffffffffffffffffffffffffff";
    const HTML: Option<&str> = Some("text/html,application/xhtml+xml,*/*;q=0.8");
    const BROWSER: Option<&str> =
        Some("Mozilla/5.0 (X11; Linux x86_64) Chrome/131.0 Safari/537.36");

    fn config(percent: &str) -> Config {
        Config::parse(percent, "", "s1").unwrap()
    }

    fn page<'a>(uri: &'a str, cookie: Option<&'a str>) -> Request<'a> {
        Request {
            uri,
            cookie,
            user_agent: BROWSER,
            accept: HTML,
        }
    }

    fn served(decision: Decision) -> Serve {
        match decision {
            Decision::Serve(serve) => serve,
            Decision::Redirect { .. } => panic!("expected a page, got {decision:?}"),
        }
    }

    /// The id whose bucket is exactly `n` under salt s1, found by search.
    fn visitor_in_bucket(n: u16) -> String {
        (0u64..10_000_000)
            .map(|i| format!("{i:032x}"))
            .find(|id| bucket(EXPERIMENT, "s1", id) == n)
            .unwrap()
    }

    #[test]
    fn golden_buckets() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("split/golden.json")).unwrap();
        let vectors = vectors.as_array().unwrap();
        assert!(vectors.len() >= 8);
        for v in vectors {
            let text = |name: &str| v[name].as_str().unwrap();
            let want = u16::try_from(v["bucket"].as_u64().unwrap()).unwrap();
            assert_eq!(
                bucket(text("experiment"), text("salt"), text("visitor")),
                want,
                "{v}"
            );
        }
    }

    #[test]
    fn percent_parses_to_basis_points() {
        for (text, points) in [
            ("0", 0),
            ("1", 100),
            ("10", 1000),
            ("12.5", 1250),
            ("0.01", 1),
            ("100", 10_000),
            (" 50 ", 5000),
        ] {
            assert_eq!(parse_percent(text).unwrap(), points, "{text}");
        }
        for bad in [
            "", "-1", "101", "100.01", "1.234", "ten", "10%", "1e2", ".5", "1000",
        ] {
            assert!(parse_percent(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn config_rejects_unknown_force_and_empty_salt() {
        assert!(Config::parse("0", "new", "s1").is_err());
        assert!(Config::parse("0", "", " ").is_err());
        assert!(Config::parse("0", "classic", "s1").unwrap().force_classic);
    }

    #[test]
    fn distribution_matches_the_percent() {
        for percent in [1u16, 10, 50] {
            let config = config(&percent.to_string());
            let n = 20_000u32;
            let new = (0..n)
                .filter(|i| {
                    let id = format!("{i:032x}");
                    let cookie = format!("mg_vid={id}");
                    served(decide(&config, &page("/", Some(&cookie)), FRESH)).variant
                        == Variant::New
                })
                .count();
            let share = f64::from(u32::try_from(new).unwrap()) / f64::from(n);
            let want = f64::from(percent) / 100.0;
            // Five standard errors of a binomial share.
            let tolerance = 5.0 * (want * (1.0 - want) / f64::from(n)).sqrt();
            assert!((share - want).abs() < tolerance, "{percent}%: got {share}");
        }
    }

    #[test]
    fn zero_and_hundred_are_exact() {
        let cookie = format!("mg_vid={}", visitor_in_bucket(0));
        assert_eq!(
            served(decide(&config("0"), &page("/", Some(&cookie)), FRESH)).variant,
            Variant::Classic
        );
        let cookie = format!("mg_vid={}", visitor_in_bucket(9999));
        assert_eq!(
            served(decide(&config("100"), &page("/", Some(&cookie)), FRESH)).variant,
            Variant::New
        );
        assert_eq!(
            served(decide(&config("99.99"), &page("/", Some(&cookie)), FRESH)).variant,
            Variant::Classic
        );
    }

    #[test]
    fn raising_the_percent_only_moves_classic_to_new() {
        let steps = ["0", "1", "10", "50", "100"];
        for i in 0..2_000u32 {
            let cookie = format!("mg_vid={i:032x}");
            let mut was_new = false;
            for step in steps {
                let new = served(decide(&config(step), &page("/", Some(&cookie)), FRESH)).variant
                    == Variant::New;
                assert!(
                    !was_new || new,
                    "visitor {i} went back to classic at {step}%"
                );
                was_new = new;
            }
        }
    }

    #[test]
    fn a_visitor_keeps_their_variant() {
        let config = config("50");
        let cookie = format!("mg_vid={VISITOR}");
        let first = served(decide(&config, &page("/", Some(&cookie)), FRESH));
        for uri in [
            "/search?query=math",
            "/courses/c1cbd1a3-2c37-3b5b-9e44-8f0b5a5a5c10",
            "/",
        ] {
            let again = served(decide(&config, &page(uri, Some(&cookie)), FRESH));
            assert_eq!(again.variant, first.variant);
            assert_eq!(again.set_cookie, None);
            assert_eq!(again.visitor.as_deref(), Some(VISITOR));
        }
    }

    #[test]
    fn a_new_visitor_gets_an_id_on_a_page_only() {
        let config = config("50");
        let serve = served(decide(&config, &page("/", None), FRESH));
        assert_eq!(serve.reason, Reason::Bucket);
        assert_eq!(serve.visitor.as_deref(), Some(FRESH));
        let set = serve.set_cookie.unwrap();
        assert!(set.starts_with(&format!("mg_vid={FRESH};")), "{set}");
        assert!(set.contains("HttpOnly") && set.contains("Max-Age=31536000"));

        let script = Request {
            accept: Some("*/*"),
            ..page("/favicon.ico", None)
        };
        let serve = served(decide(&config, &script, FRESH));
        assert_eq!(
            (serve.variant, serve.reason, serve.set_cookie),
            (Variant::Classic, Reason::NoVisitor, None)
        );
    }

    #[test]
    fn a_malformed_id_is_replaced() {
        let serve = served(decide(
            &config("50"),
            &page("/", Some("mg_vid=../../etc")),
            FRESH,
        ));
        assert_eq!(serve.visitor.as_deref(), Some(FRESH));
        assert!(serve.set_cookie.is_some());
    }

    #[test]
    fn the_choice_parameter_sets_and_clears_the_cookie() {
        let config = config("0");
        let cases = [
            (
                "/?variant=new",
                "/",
                "mg_variant=new; Path=/; Max-Age=31536000",
            ),
            (
                "/search?query=x&variant=classic&page=2",
                "/search?query=x&page=2",
                "mg_variant=classic;",
            ),
            (
                "/courses/a?variant=",
                "/courses/a",
                "mg_variant=; Path=/; Max-Age=0",
            ),
            (
                "/courses/a?variant=bogus",
                "/courses/a",
                "mg_variant=; Path=/; Max-Age=0",
            ),
        ];
        for (uri, want_location, want_cookie) in cases {
            match decide(&config, &page(uri, None), FRESH) {
                Decision::Redirect {
                    location,
                    set_cookie,
                } => {
                    assert_eq!(location, want_location, "{uri}");
                    assert!(set_cookie.starts_with(want_cookie), "{uri}: {set_cookie}");
                    assert!(!set_cookie.contains("HttpOnly"), "classic reads it");
                }
                other @ Decision::Serve(_) => panic!("{uri}: {other:?}"),
            }
        }
        // A parameter that only starts with the name is not it.
        assert!(matches!(
            decide(&config, &page("/?variants=new", None), FRESH),
            Decision::Serve(_)
        ));
    }

    #[test]
    fn the_choice_beats_the_bucket_and_the_force_switch() {
        let classic_bucket = format!("mg_vid={}", visitor_in_bucket(9999));
        let opted_in = format!("{classic_bucket}; mg_variant=new");
        for config in [config("0"), Config::parse("50", "classic", "s1").unwrap()] {
            let serve = served(decide(&config, &page("/", Some(&opted_in)), FRESH));
            assert_eq!(
                (serve.variant, serve.reason),
                (Variant::New, Reason::Choice)
            );
        }
        let new_bucket = format!("mg_vid={}; mg_variant=classic", visitor_in_bucket(0));
        let serve = served(decide(&config("100"), &page("/", Some(&new_bucket)), FRESH));
        assert_eq!(
            (serve.variant, serve.reason),
            (Variant::Classic, Reason::Choice)
        );
    }

    #[test]
    fn force_sends_everyone_else_to_classic() {
        let config = Config::parse("100", "classic", "s1").unwrap();
        let cookie = format!("mg_vid={}", visitor_in_bucket(0));
        let serve = served(decide(&config, &page("/", Some(&cookie)), FRESH));
        assert_eq!(
            (serve.variant, serve.reason, serve.set_cookie),
            (Variant::Classic, Reason::Forced, None)
        );
    }

    #[test]
    fn a_new_visitor_gets_an_id_under_the_force_and_a_choice_too() {
        // Ids are handed out whatever decides the variant, so a visitor's
        // bucket is in place before the force is lifted or the choice cleared.
        let forced = Config::parse("1", "classic", "s1").unwrap();
        let serve = served(decide(&forced, &page("/", None), FRESH));
        assert_eq!(
            (serve.variant, serve.reason, serve.visitor.as_deref()),
            (Variant::Classic, Reason::Forced, Some(FRESH))
        );
        assert!(
            serve
                .set_cookie
                .is_some_and(|c| c.starts_with("mg_vid=ffff"))
        );

        let serve = served(decide(
            &config("1"),
            &page("/", Some("mg_variant=new")),
            FRESH,
        ));
        assert_eq!(
            (serve.variant, serve.reason, serve.visitor.as_deref()),
            (Variant::New, Reason::Choice, Some(FRESH))
        );
        assert!(
            serve
                .set_cookie
                .is_some_and(|c| c.starts_with("mg_vid=ffff"))
        );

        let not_a_page = Request {
            accept: Some("*/*"),
            ..page("/", None)
        };
        let serve = served(decide(&forced, &not_a_page, FRESH));
        assert_eq!((serve.visitor, serve.set_cookie), (None, None));

        let crawler = Request {
            user_agent: Some("Mozilla/5.0 (compatible; Googlebot/2.1)"),
            ..page("/", None)
        };
        let serve = served(decide(&forced, &crawler, FRESH));
        assert_eq!((serve.visitor, serve.set_cookie), (None, None));
    }

    #[test]
    fn crawlers_get_classic_until_new_has_everyone() {
        let agents = [
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
            "Mozilla/5.0 (compatible; bingbot/2.0; +http://www.bing.com/bingbot.htm)",
            "facebookexternalhit/1.1",
            "Mediapartners-Google",
            "Mozilla/5.0 AppleWebKit/537.36 (KHTML, like Gecko; compatible; GPTBot/1.2)",
            "Mozilla/5.0 (compatible; Baiduspider/2.0)",
        ];
        let cookie = format!("mg_vid={}", visitor_in_bucket(0));
        for agent in agents {
            for (percent, want) in [("99.99", Variant::Classic), ("100", Variant::New)] {
                let request = Request {
                    user_agent: Some(agent),
                    ..page("/", Some(&cookie))
                };
                let serve = served(decide(&config(percent), &request, FRESH));
                assert_eq!(
                    (serve.variant, serve.reason, serve.set_cookie),
                    (want, Reason::Crawler, None),
                    "{agent}"
                );
            }
        }
    }

    const COURSE_UUID: &str = "/courses/c1cbd1a3-2c37-3b5b-9e44-8f0b5a5a5c10";

    #[test]
    fn new_only_paths_are_the_ones_classic_has_no_route_for() {
        for uri in [
            "/courses/cs-300",
            "/courses/cs-300/programming-ii",
            "/courses/cs-300.md",
            "/courses/null",
            "/courses/C1CBD1A3-2C37-3B5B-9E44-8F0B5A5A5C10/extra",
            "/instructors",
            "/instructors/",
            "/instructors/abc123/jane-doe",
            "/instructors?letter=M",
            "/subjects/266/computer-sciences",
            "/terms/fall-2024",
            "/timeframe?to=recent",
            "/lang?to=zh",
            "/lang/zh",
            "/ai",
            "/labs",
            "/privacy",
            "/shortlist",
            "/whats-new",
            "/flags",
            "/suggest?q=math",
            "/robots.txt",
            "/sitemap.xml",
            "/llms.txt",
            "/.well-known/traffic-advice",
        ] {
            assert!(is_new_only_path(uri), "{uri}");
        }
        for uri in [
            "/",
            "/?variant=new",
            COURSE_UUID,
            "/courses/c1cbd1a3-2c37-3b5b-9e44-8f0b5a5a5c10/",
            "/courses/C1CBD1A3-2C37-3B5B-9E44-8F0B5A5A5C10?tab=grades",
            "/courses",
            "/courses/",
            "/explore",
            "/explore/courses?page=2",
            "/search?query=math",
            "/about",
            "/toggle_dev",
            "/assets/index.js",
            "/ads.txt",
            "/favicon.ico",
            "/manifest.json",
            "/healthz",
            "/aisle",
            "/labsx",
            "/.well-known/security.txt",
            "/wp-login.php",
        ] {
            assert!(!is_new_only_path(uri), "{uri}");
        }
    }

    #[test]
    fn new_only_paths_get_new_whatever_the_variant() {
        let classic_bucket = format!("mg_vid={}", visitor_in_bucket(9999));
        let chose_classic = format!("{classic_bucket}; mg_variant=classic");
        let googlebot = Request {
            user_agent: Some("Mozilla/5.0 (compatible; Googlebot/2.1)"),
            ..page("/courses/cs-300/programming-ii", None)
        };
        for request in [
            page("/instructors/abc123/jane-doe", Some(&classic_bucket)),
            page("/courses/cs-300", Some(&chose_classic)),
            page("/timeframe", Some(&classic_bucket)),
            googlebot,
        ] {
            let serve = served(decide(&config("1"), &request, FRESH));
            assert_eq!(
                (serve.variant, serve.reason),
                (Variant::New, Reason::V2Only),
                "{}",
                request.uri
            );
        }
        // Shared paths still follow the bucket and the choice.
        let serve = served(decide(
            &config("1"),
            &page(COURSE_UUID, Some(&classic_bucket)),
            FRESH,
        ));
        assert_eq!(
            (serve.variant, serve.reason),
            (Variant::Classic, Reason::Bucket)
        );
        let serve = served(decide(
            &config("100"),
            &page("/search", Some(&chose_classic)),
            FRESH,
        ));
        assert_eq!(
            (serve.variant, serve.reason),
            (Variant::Classic, Reason::Choice)
        );
    }

    #[test]
    fn a_new_only_path_hands_out_ids_like_any_page() {
        let serve = served(decide(&config("1"), &page("/lang?to=zh", None), FRESH));
        assert_eq!(serve.visitor.as_deref(), Some(FRESH));
        assert!(
            serve
                .set_cookie
                .is_some_and(|c| c.starts_with("mg_vid=ffff"))
        );
        let crawler = Request {
            user_agent: Some("Mozilla/5.0 (compatible; bingbot/2.0)"),
            ..page("/subjects", None)
        };
        let serve = served(decide(&config("1"), &crawler, FRESH));
        assert_eq!((serve.visitor, serve.set_cookie), (None, None));
    }

    #[test]
    fn the_choice_parameter_still_redirects_on_a_new_only_path() {
        match decide(
            &config("1"),
            &page("/instructors?letter=M&variant=classic", None),
            FRESH,
        ) {
            Decision::Redirect {
                location,
                set_cookie,
            } => {
                assert_eq!(location, "/instructors?letter=M");
                assert!(
                    set_cookie.starts_with("mg_variant=classic;"),
                    "{set_cookie}"
                );
            }
            other @ Decision::Serve(_) => panic!("{other:?}"),
        }
    }

    #[test]
    fn forcing_classic_covers_new_only_paths_but_not_a_new_choice() {
        let forced = Config::parse("100", "classic", "s1").unwrap();
        let serve = served(decide(&forced, &page("/courses/cs-300", None), FRESH));
        assert_eq!(
            (serve.variant, serve.reason),
            (Variant::Classic, Reason::Forced)
        );
        let serve = served(decide(
            &forced,
            &page("/courses/cs-300", Some("mg_variant=new")),
            FRESH,
        ));
        assert_eq!(
            (serve.variant, serve.reason),
            (Variant::New, Reason::Choice)
        );
    }

    #[test]
    fn cookie_values_are_read_by_exact_name() {
        assert_eq!(cookie_value("a=1; mg_vid=x; b=2", "mg_vid"), Some("x"));
        assert_eq!(cookie_value("xmg_vid=y", "mg_vid"), None);
        assert_eq!(cookie_value("", "mg_vid"), None);
    }
}
