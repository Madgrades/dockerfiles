//! Raises the initial TCP congestion and receive windows on the host's
//! default routes, so a new connection can send a whole page (about 56 KB at
//! 40 packets) in its first round trip instead of 14 KB. A CDN usually opens
//! a new connection to the origin, so without this a 64 KB page waits about
//! three extra round trips in slow start. Runs in a container on the host's
//! network with `NET_ADMIN`.

use std::{process::Command, thread::sleep, time::Duration};

use anyhow::{Context, bail};

/// Checks every interval, since a DHCP renewal or a router advert brings a
/// route back without the windows.
pub fn tune_forever(window: u32, interval: Duration) -> anyhow::Result<()> {
    loop {
        if let Err(error) = tune(window) {
            eprintln!("error: {error:#}");
        }
        sleep(interval);
    }
}

/// Sets the windows on every default route that lacks them. A route that
/// can't be changed doesn't stop the others.
pub fn tune(window: u32) -> anyhow::Result<()> {
    let mut failed = Vec::new();
    for family in ["-4", "-6"] {
        let out = ip(&[family, "route", "show", "default"])?;
        for route in out.lines().filter(|line| !line.trim().is_empty()) {
            if is_tuned(route, window) {
                continue;
            }
            let mut args = vec![family.to_owned(), "route".into(), "change".into()];
            args.extend(base(route));
            args.extend([
                "initcwnd".into(),
                window.to_string(),
                "initrwnd".into(),
                window.to_string(),
            ]);
            match ip(&args) {
                Ok(_) => eprintln!("set initcwnd/initrwnd {window} on: {route}"),
                Err(error) => {
                    eprintln!("error: {error:#}");
                    failed.push(route.to_owned());
                }
            }
        }
    }
    if !failed.is_empty() {
        bail!("could not tune {failed:?}");
    }
    Ok(())
}

fn ip<S: AsRef<str>>(args: &[S]) -> anyhow::Result<String> {
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let out = Command::new("ip")
        .args(&args)
        .output()
        .context("could not run ip")?;
    if !out.status.success() {
        bail!(
            "ip {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Whether `route`, a line of `ip route show`, has both windows at `window`.
fn is_tuned(route: &str, window: u32) -> bool {
    let words: Vec<&str> = route.split_whitespace().collect();
    let has = |key: &str| {
        words
            .windows(2)
            .any(|pair| pair[0] == key && pair[1] == window.to_string())
    };
    has("initcwnd") && has("initrwnd")
}

/// `route` as `ip route change` arguments, without its old windows and the
/// `expires 1234sec` that ip prints for a route learned from a router advert
/// but won't accept back.
fn base(route: &str) -> Vec<String> {
    let mut words = route.split_whitespace();
    let mut kept = Vec::new();
    while let Some(word) = words.next() {
        match word {
            "initcwnd" | "initrwnd" | "expires" => {
                words.next();
            }
            _ => kept.push(word.to_owned()),
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    const DHCP: &str = "default via 192.0.2.1 dev eth0 proto dhcp src 192.0.2.10 metric 100";
    const ADVERT: &str =
        "default via fe80::1 dev eth0 proto ra metric 1024 expires 1799sec hoplimit 64 pref medium";

    #[test]
    fn an_untouched_route_isnt_tuned() {
        assert!(!is_tuned(DHCP, 40));
    }

    #[test]
    fn a_tuned_route_is() {
        assert!(is_tuned(&format!("{DHCP} initcwnd 40 initrwnd 40"), 40));
        assert!(!is_tuned(&format!("{DHCP} initcwnd 40 initrwnd 10"), 40));
        assert!(!is_tuned(&format!("{DHCP} initcwnd 10 initrwnd 40"), 40));
    }

    #[test]
    fn base_drops_old_windows() {
        assert_eq!(
            base(&format!("{DHCP} initcwnd 10 initrwnd 10")).join(" "),
            DHCP
        );
    }

    #[test]
    fn base_drops_a_router_adverts_expiry() {
        assert_eq!(
            base(ADVERT).join(" "),
            "default via fe80::1 dev eth0 proto ra metric 1024 hoplimit 64 pref medium"
        );
    }
}
