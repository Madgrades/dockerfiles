//! The split decider's HTTP side: Caddy's forward_auth asks it about each
//! madgrades.com request (caddy/Caddyfile) and routes on the headers it
//! answers with. Internal to the stack; nothing outside reaches it.
//!
//! - 200 with `X-Rollout-Variant` (classic or new), `X-Rollout-Reason`,
//!   `X-Rollout-Visitor` (for the access log) and, for a new visitor,
//!   `X-Rollout-Set-Cookie`, which Caddy adds to the visitor's response.
//! - 302 with `Location` and `Set-Cookie` for `?variant=`, which Caddy
//!   passes to the visitor as it is.
//! - `GET /healthz`: 200, for the container's healthcheck.

use std::{fs::File, io::Read, sync::Arc, thread};

use anyhow::Context;
use tiny_http::{Header, Request, Response, Server};

use super::{Config, Decision, decide};

/// Threads answering requests. Each answer is a hash and some string work,
/// so a few keep up with far more than the site's traffic.
const WORKERS: usize = 4;

pub fn serve(config: Config, address: &str) -> anyhow::Result<()> {
    let server = Arc::new(
        Server::http(address)
            .map_err(|error| anyhow::anyhow!("listening on {address}: {error}"))?,
    );
    eprintln!(
        "split: listening on {address}, new variant at {} basis points",
        config.new_basis_points()
    );
    let config = Arc::new(config);
    let workers: Vec<_> = (0..WORKERS)
        .map(|_| {
            let server = Arc::clone(&server);
            let config = Arc::clone(&config);
            thread::spawn(move || {
                for request in server.incoming_requests() {
                    if let Err(error) = answer(&config, request) {
                        eprintln!("split: {error:#}");
                    }
                }
            })
        })
        .collect();
    for worker in workers {
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("a split worker stopped"))?;
    }
    Ok(())
}

fn answer(config: &Config, request: Request) -> anyhow::Result<()> {
    if request.url() == "/healthz" {
        return Ok(request.respond(Response::empty(200))?);
    }
    let header = |name: &'static str| {
        request
            .headers()
            .iter()
            .find(|h| h.field.equiv(name))
            .map(|h| h.value.as_str().to_owned())
    };
    let uri = header("X-Forwarded-Uri").unwrap_or_else(|| "/".to_owned());
    let cookie = header("Cookie");
    let user_agent = header("User-Agent");
    let accept = header("Accept");
    let fresh = new_visitor_id()?;
    let decision = decide(
        config,
        &super::Request {
            uri: &uri,
            cookie: cookie.as_deref(),
            user_agent: user_agent.as_deref(),
            accept: accept.as_deref(),
        },
        &fresh,
    );
    let response = match decision {
        Decision::Redirect {
            location,
            set_cookie,
        } => Response::empty(302)
            .with_header(header_of("Location", &location)?)
            .with_header(header_of("Set-Cookie", &set_cookie)?)
            .with_header(header_of("Cache-Control", "no-store")?),
        Decision::Serve(serve) => {
            let mut response = Response::empty(200)
                .with_header(header_of("X-Rollout-Variant", serve.variant.as_str())?)
                .with_header(header_of("X-Rollout-Reason", serve.reason.as_str())?);
            if let Some(visitor) = &serve.visitor {
                response.add_header(header_of("X-Rollout-Visitor", visitor)?);
            }
            if let Some(set_cookie) = &serve.set_cookie {
                response.add_header(header_of("X-Rollout-Set-Cookie", set_cookie)?);
            }
            response
        }
    };
    Ok(request.respond(response)?)
}

fn header_of(name: &str, value: &str) -> anyhow::Result<Header> {
    Header::from_bytes(name.as_bytes(), value.as_bytes())
        .map_err(|()| anyhow::anyhow!("header {name} can't hold {value:?}"))
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// 16 random bytes from the kernel, as 32 lowercase hex characters.
fn new_visitor_id() -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .context("reading /dev/urandom")?;
    Ok(bytes.iter().fold(String::with_capacity(32), |mut id, b| {
        id.push(char::from(HEX[usize::from(b >> 4)]));
        id.push(char::from(HEX[usize::from(b & 0xf)]));
        id
    }))
}
