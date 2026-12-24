# Decisions

## The deployer is a Rust binary in an image (2026-12)

The deployer pulls the checkout, runs v1's jobs, rolls services without
dropping requests and replaces itself; the route tuner parses and rewrites
the host's default routes. Together that is a few hundred lines of logic
with error handling that matters (a quiet failure can ship half a deploy),
past what shell is good for. It is one small Rust binary (`stack-tools/`,
clap and anyhow only) that drives the `docker`, `git` and `ip` commands,
built into one image with the Docker CLI, the Compose plugin, git and
iproute2. Why not a TypeScript tool: the stack's other tooling is Rust, and a
static binary keeps the image to the CLIs it drives.

It keeps no state. Compose labels each container with its config's hash,
so "what changed" is always the running containers against the checkout,
and a restart deploys again safely.

## Pins live in the repo, per environment (2026-12)

`.env` holds what is particular to a host. The images an environment runs
are in `compose.<environment>.yml`, so a merge is the deploy and a revert
is the rollback, and Dependabot can bump them.

## Caddy serves HTTP, and HTTPS from the CDN as a layer (2026-12)

Visitors' TLS ends at the CDN in front of every deployment, so Caddy
publishes one HTTP port and needs no certificates. That leaves the last leg,
with its cookies and tokens, unencrypted, so `compose.tls.yml` adds HTTPS
with a certificate the CDN trusts. It is a layer, not a setting, so a host
without it keeps the same Caddy container, and HTTP stays beside it so each
host name can move, and go back, at the CDN alone. Caddy gets no certificate
of its own (`auto_https off`): only the CDN connects, and ACME checks would
have to pass through it. It reloads its Caddyfile with
`--watch`, which drops no request, so no deploy step restarts it.

## The v2 rollout splits madgrades.com at Caddy, with a small decider (2026-12)

madgrades.com moves from v1 (static, served from its own host) to v2 (the
site service) gradually: both at the same URLs, each visitor sticking to
one, the share raised step by step (Madgrades/madgrades.com#633). Caddy
already fronts the site, so it fronts v1 too. The one thing Caddy can't do
is the assignment, a SHA-256 hash of the experiment, a salt and the
visitor's id mod 10000, which keeps later experiments independent of each
other. So `madgrades-stack split` (`stack-tools/src/split.rs`, a pure
function plus a small HTTP server) answers Caddy's `forward_auth` with the
variant and any cookie to set, and Caddy proxies to that variant.

- Neither site knows about the rollout, and the decider is off the classic
  path's failure modes: if it or the site doesn't answer, Caddy serves
  classic (`handle_errors`).
- Its settings are environment variables pinned in
  `compose.production.yml`, and the deployer rolls it like the site (a
  second container, then the old one stops), so a weight change is a merge
  and drops no request. Caddy's own environment would have meant
  recreating Caddy for every step.
- Why not the v2 site as the front door: classic would then depend on the
  site's process. Why not Cloudflare Workers: the request volume passes the
  free tier, and the split would live outside this repo. Why not Caddy
  alone: its expressions have no hash function; a bucket cookie made from
  Caddy's request UUID would work for this split but not for independent
  experiments later.
- `split/golden.json` pins the hash with vectors computed independently
  (Python's hashlib), so a later implementation in api-v2 can prove it
  assigns the same buckets.
- Paths classic has no route for (`/courses/<code>`, `/instructors/...`,
  `/timeframe`, `/lang`, robots.txt and the rest in `split.rs`) get new
  for every visitor and crawler, logged with reason `v2_only` and left out
  of the rollout's comparisons (Madgrades/madgrades.com#756). Classic
  answers them with its app shell behind a 200, a soft 404, and they have
  no classic version to compare against. `ROLLOUT_FORCE=classic` still
  covers them, since it is the rollback.

## A deploy checks .env against one list of variables (2026-12)

Production's site ran for hours without its uptime key, which beta had: the
site starts without it and only shows an Unknown badge (madgrades.com#670).
So `env-schema.txt` lists every variable `.env` may define as required,
feature (required on beta and production, which `MADGRADES_ENV`, pinned in
`compose.<environment>.yml`, says) or optional, with the profile, layer or
value it depends on, and the deployer checks `.env` against it before it
changes anything.

- One list for both environments, instead of comparing the two `.env`s:
  they live on different hosts and neither deployer sees the other. An
  unlisted variable fails, so a key added to one host's `.env` must be
  listed, and listing it as required or feature makes the other host need
  it. The allowed differences are what the list says: optional entries and
  conditions such as `profile:v1`.
- Compose's own `${VAR:?}` can't do this: it fails a variable for every
  profile, used or not, and knows nothing of environments.
- After a beta or production deploy the deployer reads the site's
  `/readyz` and home page, so a setting that is present but wrong (an
  expired key) fails loudly too.
- Alerts are a POST to `MADGRADES_ALERT_URL` with curl, added to the image
  for that: a webhook works with any notifier, and the image had no HTTP
  client for HTTPS.

## site-v2 deploys continuously, with a watch and rollback on the host (2026-12-12)

A merged madgrades.com change took a median of about 3.7 hours to reach
the sites, waiting for someone to open and merge a pin PR. Now
madgrades.com's `v2` workflow opens the pin PR itself once main is green,
and it merges itself (README.md, "Continuous deployment").

- A pin PR, not a deployer that follows a "latest green" tag: `main` stays
  the deployed state, so a revert is still the rollback, every deploy has
  a commit and checks, and the hosts need no registry polling or new
  state. The madgrades-automator app (installed on the org, its ID and key
  in org secrets) opens it, because a PR opened with a workflow's
  `GITHUB_TOKEN` runs no checks and so could never auto-merge.
- The watch runs in the deployer, the only place that sees the site from
  inside the stack and Caddy's split log, which stays on the host. It
  rolls back locally at once, through a gitignored Compose override held
  until main pins another site image, since
  GitHub has no access to a host and a host has no write access to GitHub.
- GitHub learns of a rollback from the footer revision the live sites
  show, which is public: `Verify deploy` re-pins the previous image and
  opens an issue, so `main` matches what runs again. No host credential is
  added.
- `/readyz` must fail three checks in a row, not once: a single slow
  UptimeRobot answer fails one check for a minute (src/smoke.rs). The 5xx
  rate needs at least 3 errors, so one error among the first requests
  after a deploy doesn't roll it back.

## Abusive clients are blocked from api-v2's own summaries (2026-12-18)

One cloud address made about 600 api-v2 calls a minute for 14 hours,
about a fifth of them refused by the rate limits, and never slowed down;
the production host swapped and every visitor's p95 tripled until it was
found by hand and listed in `MADGRADES_BLOCKED_IPS`. Now the `abusers`
service finds such a client and blocks it at Caddy for a day
(`stack-tools/src/abusers.rs`, README.md "Abusive clients").

- In stack-tools, reading api-v2's log, not in api-v2: the signal is
  already logged every 10 minutes, so api-v2 doesn't change; the block has
  to be at Caddy, whose config and volume are here, before a request costs
  the site or api-v2 anything; api-v2's counts start again with each
  rollout and each container keeps its own, while the log covers both;
  and the exemptions and the day's length are operations policy that
  changes with a merge here, not an api-v2 release through the beta. The
  cost is depending on the log line's format: `summary.rs`'s tests pin
  it, and a format change finds no summaries, which blocks nothing and
  logs a warning.
- The rule (`rule.rs`), 200 or more calls a minute with 2% or more of
  them refused, in each of 3 summaries in a row, was replayed over
  production's five days of summaries: it matches only the client above
  (4% to 60% refused), 30 minutes in instead of 14 hours. Refusals alone
  would match short bursts; a rate alone would match busy visitors, who
  reach about 250 a minute unrefused; the share keeps one refusal in a
  tight bucket (signing in, MCP) from condemning a busy shared address. A UW-Madison
  network made 190 to 440 a minute, refused, for half an hour, which is
  why campus is exempt whatever the rule says.
- One exact IPv4 address only. api-v2 counts an IPv6 caller as its /56,
  which may be a whole household or more, and doesn't log the address,
  so an IPv6 offender is only reported. Never a range.
- Exempt (`exempt.rs`): UW-Madison's AS59 prefixes, kept in the code with
  their source; loopback and private ranges, which hold the Docker
  networks; and the crawlers' published lists. A list that can't be read
  holds back every block, rather than risk blocking a crawler. The check
  cookie passes an automatic block at Caddy: our own agents and link
  checks can be the busiest callers, and the cookie is all Caddy can see
  of them. Anyone sending it gets past an automatic block, but not past
  `MADGRADES_BLOCKED_IPS`, which stays the tool for a client that does:
  a blocked address api-v2 still sees at an offender's rate is reported
  for that. Matching the cookie against the check key instead would leave
  agents without the key (which production doesn't set) blockable.
- Applied through a Caddyfile piece in a volume, imported with a glob:
  Caddy's `--watch` re-reads imported files (checked with the pinned Caddy
  2.11), a failed reload keeps the running config, and a glob matching no
  file is no error, so Caddy starts without it. The piece holds only
  addresses Rust parsed and is replaced by a rename, so Caddy never reads
  a half-written one. Why not a `forward_auth` check per request: a hop on
  every request, and a failure mode on the API's path. Why not the admin
  API: it is off, and turning it on for this would open more than it needs.
- Blocks end after 24 hours on their own, twice over: the detector drops
  them before it reads the log, and each matcher in the piece carries its
  end, which Caddy checks per request, so a block can't outlive a stopped
  detector. The state (`state.tsv`, with a lock for the commands run by
  hand) lives in the volume, so a restart keeps them. Alerts go out only
  after the state is saved.
- A crawler list that can't be read is tried again every minute, and the
  offenders it holds back aren't remembered, so they are decided again
  once it reads.
