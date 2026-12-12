//! The check after a beta or production deploy: the site's `/readyz` says
//! every feature it needs is configured and working, and its home page shows
//! no degraded state, such as the grey "Unknown" uptime badge production
//! once served for hours because a key was missing from its `.env`.

use std::{
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    thread::sleep,
    time::Duration,
};

use anyhow::{Context, bail};

/// Where the deployer reaches the site, on the stack's network.
pub const SITE: &str = "site:8080";

/// Tries a few times, since UptimeRobot answering slowly once makes the
/// badge Unknown for a minute (madgrades.com `src/site/uptime.ts`).
const ATTEMPTS: u32 = 4;
const BETWEEN: Duration = Duration::from_secs(20);
const TIMEOUT: Duration = Duration::from_secs(15);

/// Checks the site at `addr`, retrying, and fails with the last problem.
pub fn check(addr: &str) -> anyhow::Result<()> {
    let mut last = None;
    for attempt in 1..=ATTEMPTS {
        match check_once(addr) {
            Ok(()) => {
                eprintln!("Smoke check passed: {addr} is ready");
                return Ok(());
            }
            Err(error) => {
                eprintln!("Smoke check {attempt} of {ATTEMPTS} failed: {error:#}");
                last = Some(error);
            }
        }
        if attempt < ATTEMPTS {
            sleep(BETWEEN);
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no smoke check ran")))
        .context("the site isn't ready after the deploy")
}

fn check_once(addr: &str) -> anyhow::Result<()> {
    ready(addr)?;
    let (status, body) = get(addr, "/")?;
    judge_page(status, &body)
}

/// Whether the site at `addr` says it is ready, once.
pub fn ready(addr: &str) -> anyhow::Result<()> {
    let (status, body) = get(addr, "/readyz")?;
    judge_readiness(status, &body)
}

/// `/readyz` answers 200 when ready; its body names what isn't, by name
/// only, so it is safe to log.
pub fn judge_readiness(status: u16, body: &str) -> anyhow::Result<()> {
    match status {
        200 => Ok(()),
        // An image from before /readyz: the page check below still runs.
        404 => {
            eprintln!("warning: /readyz answered 404; the site's image predates it");
            Ok(())
        }
        _ => bail!("/readyz answered {status}:\n{}", body.trim()),
    }
}

/// The home page answers 200 without a degraded state visitors would see.
pub fn judge_page(status: u16, html: &str) -> anyhow::Result<()> {
    if status != 200 {
        bail!("the home page answered {status}");
    }
    // The footer's badge is grey only when the uptime is unknown.
    if html.contains("class=\"badge uptime grey") {
        bail!("the home page shows the uptime badge as Unknown");
    }
    Ok(())
}

/// A plain HTTP/1.0 GET, so the connection closes with the body and no
/// client library is needed: the status and the body.
fn get(addr: &str, path: &str) -> anyhow::Result<(u16, String)> {
    let socket = addr
        .to_socket_addrs()
        .with_context(|| format!("could not resolve {addr}"))?
        .next()
        .with_context(|| format!("{addr} has no address"))?;
    let mut stream = TcpStream::connect_timeout(&socket, TIMEOUT)
        .with_context(|| format!("could not connect to {addr}"))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let host = addr.split(':').next().unwrap_or(addr);
    // One write, so the request arrives whole.
    let request = format!(
        "GET {path} HTTP/1.0\r\nHost: {host}\r\nUser-Agent: madgrades-stack\r\nAccept: text/html,application/json\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .with_context(|| format!("reading {path} from {addr}"))?;
    parse_response(&String::from_utf8_lossy(&response))
}

fn parse_response(response: &str) -> anyhow::Result<(u16, String)> {
    let (head, body) = response
        .split_once("\r\n\r\n")
        .context("the response has no end of headers")?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .context("the response has no status line")?;
    Ok((status, body.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_passes_on_200_only() {
        assert!(judge_readiness(200, "{}").is_ok());
        let error = judge_readiness(503, "{\"missing\": [\"UPTIME_ROBOT_API_KEY\"]}\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("503") && error.contains("UPTIME_ROBOT_API_KEY"));
        assert!(judge_readiness(404, "").is_ok());
    }

    #[test]
    fn the_unknown_uptime_badge_fails() {
        let page = r#"<a class="badge uptime grey astro-vhe7u5ze" href="x">Unknown</a>"#;
        assert!(judge_page(200, page).is_err());
        let page = r#"<a class="badge uptime green astro-vhe7u5ze" href="x">99.9%</a>"#;
        assert!(judge_page(200, page).is_ok());
        assert!(judge_page(500, page).is_err());
    }

    #[test]
    fn parses_a_response() {
        assert_eq!(
            parse_response("HTTP/1.1 503 Service Unavailable\r\nA: b\r\n\r\n{}\n").unwrap(),
            (503, "{}\n".to_owned())
        );
        assert!(parse_response("garbage").is_err());
    }

    #[test]
    fn gets_from_a_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 512];
            let n = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..n]).into_owned();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nok\n")
                .unwrap();
            request
        });
        assert_eq!(get(&addr, "/readyz").unwrap(), (200, "ok\n".to_owned()));
        assert!(
            server
                .join()
                .unwrap()
                .starts_with("GET /readyz HTTP/1.0\r\n")
        );
    }
}
