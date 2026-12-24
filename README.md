# dockerfiles

The Docker Compose stack that runs [Madgrades](https://madgrades.com): the
[v2 API](https://github.com/Madgrades/api.madgrades.com) (api-v2), the v2
website (site-v2), the Rails v1 API with MariaDB and Elasticsearch, Caddy in
front of them, and a deployer that keeps the stack at the commit `main` is
at. Every deployment runs the same files; everything that differs between
deployments is in its `.env`.

## Running it

A host needs Docker with the Compose plugin, and nothing else:

```sh
git clone https://github.com/Madgrades/dockerfiles.git madgrades
cd madgrades
(umask 077 && cp .env.example .env)   # then fill in .env
docker compose up -d
```

Run `docker compose` from the checkout: the deployer mounts it at the same
path it has on the host.

With the `site` profile, the site needs a key in its api-v2. Make one
straight into `.env`, never onto the screen, then start again:

```sh
key=$(docker compose run --rm -T api-v2 site-key create --origin https://beta.madgrades.com 2>/dev/null)
printf 'SITE_KEY=%s\n' "$key" >>.env; unset key
docker compose up -d
```

## What runs

| Service | Profile | What |
| --- | --- | --- |
| `caddy` | always | The front door. Serves the host names in `.env` over HTTP, and over HTTPS too with `compose.tls.yml`, refuses peers outside `MADGRADES_EDGE_PEERS` with 403, and passes the visitor's address from `MADGRADES_VISITOR_IP_HEADER` on as `X-Forwarded-For`. Reloads `caddy/Caddyfile` by itself when it changes. |
| `api-v2` | always | The v2 API, with `api-v2/public.textproto` (public API, sign-in, `/v1` forwarded to `api`) or `api-v2/internal.textproto` (only the site calls it). |
| `deployer` | always | Deploys each new commit of the checkout (below). |
| `abusers` | always | Blocks clients that ignore api-v2's rate limits for a day ("Abusive clients", below). |
| `site` | `site` | site-v2, calling api-v2. |
| `split` | `split` | During the v2 rollout: decides for Caddy whether each request to `MADGRADES_SPLIT_HOST` gets classic (v1, from `MADGRADES_V1_ORIGIN`) or new (the site); paths only new has get new whatever the variant. Its settings, `ROLLOUT_NEW_PERCENT` and `ROLLOUT_FORCE`, are pinned in `compose.production.yml`. |
| `api`, `database`, `elasticsearch` | `v1` | The Rails v1 API and its databases. |
| `fetch-seed-data`, `migrate`, `seed` | `v1-jobs` | v1's one-off jobs, which the deployer runs. |
| `tune-routes` | `tune-routes` | Raises the host's initial TCP window to `MADGRADES_INITCWND` packets on its default IPv4 and IPv6 routes, every few minutes (host network, `NET_ADMIN`). |

The files:

- `compose.yml`: the stack.
- `compose.production.yml`, `compose.beta.yml`: each environment's api-v2
  and site-v2 image pins, layered over it, and its own settings: the
  rollout's share on production, and on beta `MADGRADES_SITE_MOVED_TO`,
  which sends its visitors to madgrades.com (`moved_site` in
  `caddy/Caddyfile`).
- `compose.edge-network.yml`: for a host whose own reverse proxy owns the
  web ports. Caddy publishes no port and joins that proxy's network as
  `MADGRADES_EDGE_ALIAS`; point the proxy at it on port 80 and have it pass
  `X-Forwarded-Proto` through.
- `compose.tls.yml`: HTTPS from the CDN to Caddy, beside HTTP ("HTTPS from
  the CDN", below).
- `caddy/Caddyfile`, `api-v2/*.textproto`: their config, filled from `.env`.
- `stack-tools/`: the deployer and the route tuner, one small Rust binary
  in the `ghcr.io/madgrades/stack-tools` image.
- `env-schema.txt`: every variable `.env` may define, whether it is
  required, a feature (required on beta and production) or optional, and
  when it applies. Every deploy checks `.env` against it.

## Variables

`.env.example` documents each one. The main ones:

| Variable | What |
| --- | --- |
| `COMPOSE_PROJECT_NAME` | The project; containers and volumes are named after it. |
| `COMPOSE_FILE` | `compose.yml:compose.<environment>.yml`, plus `:compose.edge-network.yml` behind another reverse proxy. |
| `COMPOSE_PROFILES` | Which of `v1`, `site`, `tune-routes` run. |
| `MADGRADES_API_HOST`, `MADGRADES_SITE_HOST` | The public host names Caddy serves api-v2 and the site at; empty for none. |
| `MADGRADES_REDIRECT_HOST`, `MADGRADES_REDIRECT_TO` | A host name redirected elsewhere, such as www to the apex. |
| `MADGRADES_SPLIT_HOST`, `MADGRADES_V1_ORIGIN` | During the v2 rollout (`split` profile): the host split between v1 and the site, and where v1's static build is served from. |
| `MADGRADES_SITE_NOINDEX` | `true` asks search engines not to index the site. |
| `MADGRADES_EDGE_PEERS` | The CDN's ranges; every other peer gets 403. `0.0.0.0/0 ::/0` turns the check off. |
| `MADGRADES_VISITOR_IP_HEADER` | The CDN's header with the visitor's address. |
| `MADGRADES_BLOCKED_IPS` | Visitor addresses Caddy answers with 403, space separated: clients that keep going after the rate limits turn them away. Each must match the CDN's header exactly (IPv6 in lowercase, compressed form, as the logs show it; no ranges). Empty blocks none. A change takes effect only when Caddy is recreated: `docker compose up -d caddy`. The abuse detector's blocks (below) need neither. |
| `MADGRADES_HTTP_PORT` | The port Caddy publishes as the front door. |
| `MADGRADES_TLS_DIR`, `MADGRADES_HTTPS_PORT` | With `compose.tls.yml`: the folder with `origin.pem` and `origin.key`, and the port Caddy publishes for HTTPS (443). |
| `MADGRADES_EDGE_NETWORK`, `MADGRADES_EDGE_ALIAS`, `MADGRADES_FRONT_PROXIES` | Behind another reverse proxy: its network, Caddy's name there, and that network's subnet. |
| `MADGRADES_API_V2_CONFIG` | `public` or `internal`. |
| `MADGRADES_GITHUB_CLIENT_SECRET`, `MADGRADES_COOKIE_KEY`, `MADGRADES_GITHUB_TOKEN` | api-v2's secrets, with `public` only. |
| `MADGRADES_CHECK_KEY` | Optional: the key our automated checks send through the site, so api-v2 counts their calls apart from visitors' (api.madgrades.com#269). Set on beta. |
| `SITE_KEY`, `UPTIME_ROBOT_API_KEY` | The site's key in its api-v2, and the status badge key (a feature: required on beta and production). |
| `MADGRADES_FLAG_KEY` | Signs the owner's cookie for the site's unfinished features (madgrades.com docs/FEATURE-FLAGS.md); required by the site on beta and production. |
| `MADGRADES_FLAGS_OFF` | Feature flags forced off for everyone: names separated by commas, or `*`. |
| `SNOWFALL_DEFAULT_ON` | `true` starts the site's winter snow on for visitors who haven't chosen; off by default. |
| `SECRET_KEY_BASE`, `GITHUB_KEY`, `GITHUB_SECRET`, `MYSQL_*` | v1's secrets. |
| `MADGRADES_DEPLOY_INTERVAL`, `MADGRADES_ROLLOUT_TIMEOUT` | How often the deployer pulls (60 s by default, so a merged pin is live within about a minute), and how long a new container gets to turn healthy. |
| `MADGRADES_ALERT_URL` | Optional: where the deployer POSTs a message when a deploy fails, when `git pull` or a deploy fails three times in a row (and again once it works), when the disk drops under 15% free, and when old images can't be removed after a deploy, such as an ntfy.sh topic. |
| `*_CPUS`, `*_MEM_LIMIT` | Each service's CPU and memory caps. |

## HTTPS from the CDN

By default the CDN reaches Caddy over plain HTTP. `compose.tls.yml` adds
HTTPS on port 443 with a certificate the CDN trusts, such as a Cloudflare
Origin CA one, for the same host names, with the same peer check. Port 80
keeps answering, so host names can move one at a time.

1. Make the key on the host, outside the checkout; it never leaves the
   host, only the request (`origin.csr`) does:

   ```sh
   mkdir -m 700 ~/madgrades-tls && cd ~/madgrades-tls
   (umask 077 && openssl req -new -newkey rsa:2048 -nodes -keyout origin.key \
     -out origin.csr -subj /CN=madgrades.com)
   ```

2. Have the CDN sign `origin.csr` for every host name Caddy serves, and save
   the certificate as `origin.pem` beside the key. Both must print the same:

   ```sh
   openssl x509 -in origin.pem -noout -pubkey | sha256sum
   openssl pkey -in origin.key -pubout | sha256sum
   ```

3. Let the CDN, and only it, reach port 443 in the host's firewall.
4. In `.env`, set `MADGRADES_TLS_DIR` to the folder's absolute path and add
   `:compose.tls.yml` to `COMPOSE_FILE`, then `docker compose up -d caddy`.
   That recreates Caddy: a second or two without it.
5. Move one host name at a time to a strict TLS mode at the CDN. To go back,
   set its mode back; port 80 still answers.

Caddy reads the certificate when it starts, so after replacing the files run
`docker compose restart caddy`; `--watch` only follows the Caddyfile.
Behind another reverse proxy (`compose.edge-network.yml`), the certificate
belongs in that proxy instead. `caddy/test/tls_test.py` tests all this.

## Deploying

`main` is the deployed state: every image is pinned by digest, and each
deployment's deployer pulls `main` every `MADGRADES_DEPLOY_INTERVAL` seconds.
GitHub needs no access to any host.

- **Deploy:** merge a change to a pin. site-v2 is pinned automatically
  (below). A new api-v2 goes to `compose.beta.yml` first; promoting it is
  copying the pin to `compose.production.yml`. Dependabot opens PRs for the
  other images.
- **Roll back:** revert that change on `main`. The previous image is still
  on the host (see "Old images"), so a revert starts without a download.
- **Never change a host by hand.** The deployer puts every service back
  to what `main` pins at its next pull, so a hand change is lost and the
  repo stops saying what runs.

Pinning api-v2 by hand: take the digest from Madgrades/api.madgrades.com's
`v2` workflow run on the merge commit (not v1's "Build and Publish", which
finishes earlier), and check the image was built after the merge
(`docker buildx imagetools inspect ghcr.io/madgrades/api-v2@<digest>`).
After the deploy, the site's `/version.json` reports the api-v2 commit it
reaches (`apiRevision`).

This repository is public: describe hosts in neutral terms ("the
production host") in files, issues and pull requests, and keep addresses,
host names, providers and locations in `.env` and the private runbooks.

### Continuous deployment of site-v2

1. When madgrades.com's `v2` workflow passes on `main` (check, end-to-end
   and the Docker image, which it pushes), its `pin` job runs
   `scripts/pin-site-v2` here with the madgrades-automator app's token: a
   PR pinning the new image in `compose.beta.yml` and
   `compose.production.yml`, with auto-merge on. It pins only a commit newer
   than the pinned one and than every open automatic pin, and closes the
   older automatic pins and rollbacks it supersedes.
2. A PR that only moves image pins skips the stack-tools build and the
   split tests (`Changes` in `.github/workflows/stack.yml`), so its required
   checks pass in about a minute and it merges itself.
3. Each deployer pulls it within `MADGRADES_DEPLOY_INTERVAL` and rolls the
   site.
4. **The watch.** On the beta and production, after a deploy that changed
   the site's image, the deployer checks `/readyz` every 30 seconds for 10
   minutes and, where the split runs, the new variant's 5xx rate in Caddy's
   split log since the deploy (`stack-tools/src/watch.rs`). Three failed
   `/readyz` checks in a row, or a 5xx rate over 0.5% (at least 3 errors),
   fail it. The deployer deploys nothing else meanwhile, so when main pins a
   newer site image, the watch ends early as a pass after a tick whose
   checks passed, and the newer image gets its own watch; a failing watch
   always rolls back first.
5. **Rollback.** A failed watch puts the site back on the image it
   replaced at once, through `compose.rollback.yml` (gitignored, which the
   deployer adds to every Compose command until main pins another site
   image), and alerts `MADGRADES_ALERT_URL` (`stack-tools/src/rollback.rs`).
   Run `docker compose` by hand on a host with `COMPOSE_FILE` including it
   while it exists, or the bad image comes back. A deployer restarted during
   a watch doesn't resume it. The new variant's 502 to 504 answers are
   served by classic instead, so the 5xx rate sees the site's own 500s;
   `/readyz` catches a site that stopped answering.
6. **Back in git.** `Verify deploy` (`scripts/verify-deploy`) follows each
   site-v2 pin on `main` to each live site's footer revision. If a site
   never shows the pinned commit within 20 minutes, or shows another one in
   three reads in a row after it went live, it opens a PR pinning the
   previous image there (auto-merge on; none when an open automatic pin
   already supersedes it) and an issue, so `main` says what runs.

From a merge on madgrades.com to live: main's `v2` run (about 10 to 12
minutes), the pin PR (about 1), then the deployer's next pull (up to
`MADGRADES_DEPLOY_INTERVAL`) and the rollout (under a minute).

### Continuous deployment of course data

api-v2 serves the course-db release that `MADGRADES_COURSE_DB_RELEASE`
names in `compose.<environment>.yml`. With it unset, api-v2 follows
course-db's latest release, as before the pins; course-db marks a release
the latest once production pins it. The pin takes effect only with an
api-v2 image built from Madgrades/api.madgrades.com#315 or later; older
images ignore it.

1. Each course-db release runs its gates before it is published: the
   database checks (`scripts/vet_db_pr.py` against the previous release)
   and madgrades-verifier (CSV gates, a census of the database against the
   CSVs, and live canaries against api-v2 and site-v2 booted from the
   images `compose.beta.yml` pins). A failed gate publishes nothing.
2. A release that passes is published, marked as not GitHub's latest
   release, with both reports attached, so nothing that follows the latest
   release picks it up early, and
   course-db's release workflow runs `scripts/pin-course-db <tag> beta`
   here: a PR moving the beta's pin, with auto-merge on. The script pins
   only a release whose `verify-report.json` says it passed, only one newer
   than the pinned release and than every open automatic pin, and closes
   the older automatic pins it supersedes.
3. Like an image pin, a PR that only moves data pins skips the stack-tools
   build and the split tests, so it merges itself in about a minute. The
   deployer rolls api-v2, and the site with it; the new api-v2 reports
   healthy only once it has downloaded and opened the pinned release, so
   the old one serves until then. A download slower than
   `MADGRADES_ROLLOUT_TIMEOUT` fails the rollout, which is tried again at
   the next interval, with the old api-v2 still serving.
4. Every hour, course-db's promote workflow looks at the beta's pin. Once it
   has been on `main` for an hour, it runs the verifier's canaries against
   the beta itself, with that release. If they pass, it runs
   `scripts/pin-course-db <tag> production`.

Closing a pin's PR without merging it stops that pin: the script never opens
it again. Rolling data back is reverting the pin's PR (or editing the pin by
hand).
api-v2 keeps the newest release besides the one it serves on disk, so
going back one pin needs no download. The script never pins a release an
environment has moved away from, so the promote workflow leaves a rolled
back production alone even while the beta still pins the release.

From a course-db merge to the beta: the release build and its gates (about
15 to 20 minutes), the pin PR (about 1), then the deployer's next pull and
api-v2's download. To production: about an hour to 2 more, the soak plus
the next hourly promote run.

`MADGRADES_ENV` (`beta` or `production`) is pinned for the site and the
deployer in `compose.<environment>.yml`, not in `.env`, so no host can leave
it out.

On a new commit the deployer:

1. checks `.env` against `env-schema.txt`: every required variable its
   profiles need is set, and on beta and production every feature
   variable too, and every variable in `.env` is listed there. A failure
   names the variables (never values), changes nothing and alerts. Both
   environments are held to the same list, so a key added to one `.env`
   and not the other fails until it is listed for both or as optional;
2. pulls the pinned images, so a missing one fails before anything changes;
3. starts MariaDB and Elasticsearch and waits until they are healthy;
4. with v1, fetches the seed data when its image changed, runs the
   migrations when v1's image or the seed data changed, and reseeds when the
   seed data changed;
5. rolls `api`, `api-v2` and the site, in that order, without dropping a
   request, and the site again whenever api-v2 changed, since it caches API
   answers;
6. recreates whatever else changed, such as Caddy's image, and removes the
   containers of services the stack no longer has;
7. on beta and production, when the site's image changed, watches it for
   10 minutes and rolls it back on a failure (below); then reads the
   site's `/readyz` and home page and fails, alerting, on anything missing
   or degraded, such as the uptime badge reading Unknown; it tries again
   at the next interval;
8. replaces itself last, through a one-off container of its own service;
9. once the deploy has passed (after a watch that rolled the site back
   too, when the rolled-back site passes the check), removes the stack's
   images that no container uses (below).

**Old images.** Every pin leaves the image it replaced, 300 to 400 MB for
site-v2 and api-v2, so after each successful deploy the deployer removes
the images of the stack's own `ghcr.io/madgrades/` repositories that no
container, running or stopped, was made from (`stack-tools/src/prune.rs`).
Public images such as `caddy` or `mariadb` are left alone, since another
project on the host may share them. It keeps every image
the checkout's files name in any profile (with a rollback override too),
and, for each of the stack's repositories, the images `compose.yml` and the
environment's pins file pinned before the current ones, found in their git
history, so reverting a pin, or the deploy check's re-pin, starts without a
download. When it can't be sure of those, such as in a shallow clone, it
removes nothing and logs why. It only runs `docker image rm`, never with
`--force`, and never touches volumes, containers, networks or the build
cache. When `git pull` or an image pull fails with a full disk (ENOSPC),
it removes them at once and tries again, once.

**Alerts.** Besides a failed deploy, the deployer alerts
`MADGRADES_ALERT_URL` when `git pull` or a deploy fails three times in a
row (it keeps trying every interval, and says when it works again), and
when the disk the checkout is on drops under 15% free, checked every
interval. It also alerts when removing old images after a deploy fails,
such as in a shallow clone, once until a later deploy removes them again,
since the disk fills while it does. It keeps no state, so a restart, such
as for a new stack-tools pin, starts the counts again and alerts again for
a disk still under 15%.

A rollout starts a second container beside the old one, waits until Docker
reports it healthy (the image's `HEALTHCHECK`), then stops the old one,
which finishes its requests in flight within `stop_grace_period`. Caddy
reaches the service by its Docker DNS name, which lists both while they
overlap, and retries a failed request for up to 5 s. A new container that
isn't healthy within `MADGRADES_ROLLOUT_TIMEOUT` is removed, the old one
keeps serving, and the deploy is tried again at the next interval. Compose
labels every container with the hash of its config, so the deployer keeps no
state: an unchanged service is left alone.

## Operating it

- State and logs: `docker compose ps`, `docker compose logs --tail 100 deployer`.
- Deploy again now: `docker compose restart deployer`.
- Check `.env` before a deploy (names only, never values):
  `docker compose exec deployer madgrades-stack check-env`.
- Replace a container without dropping requests, such as to clear the
  site's cache: `docker compose exec deployer madgrades-stack rollout --force site`.
- Turn the site's winter snow on by default (or back off): set
  `SNOWFALL_DEFAULT_ON=true` (or `false`) in `.env` without printing it,
  then `docker compose exec deployer madgrades-stack rollout --force site`.
- Turn on the site's unfinished features in your browser: make a one-time
  link with `docker compose exec site /nodejs/bin/node scripts/flags-link.ts`
  and open it (madgrades.com docs/FEATURE-FLAGS.md).
- Turn a feature off for everyone (the kill switch): set
  `MADGRADES_FLAGS_OFF=name1,name2` (or `*`) in `.env`, then
  `docker compose exec deployer madgrades-stack rollout --force site`.
- Reseed v1: `docker compose exec deployer madgrades-stack reseed`.
- Remove old images now, as each deploy does (add `--dry-run` to only list
  them): `docker compose exec deployer madgrades-stack prune-images`.
- The v2 rollout's numbers per variant (errors, 404s, upstream time,
  requests per visitor, opt-outs, sample ratio), from Caddy's split access
  log, which stays on the host: `docker compose exec -T caddy sh -c 'cat
  /data/logs/split*.log' | scripts/rollout/report --since 2026-12-20T00:00
  --new-percent 1`. `caddy/test/split_test.py` tests the split end to end.
  It leaves out our own traffic (below), ids that asked for `?staging=1`,
  and requests with no visitor id that aren't page loads. Requests for
  v2-only paths count toward the visitor's own variant (classic visitors'
  get a row of their own); the 404 rate leaves out API probes, scanners and
  assets, and the most common 404 paths are listed. Classic's 404 rate is
  understated, since its single-page app answers 200 for any path.
- Don't change an image by hand: the deployer goes back to the pin. Pin it
  instead.

## Abusive clients

A client that keeps calling after api-v2's rate limits refuse it slows the
site for everyone, so the `abusers` service blocks it at Caddy for 24
hours (`stack-tools/src/abusers.rs`, docs/DECISIONS.md).

- **The rule.** api-v2 logs each of its busiest callers' calls every 10
  minutes (`call rate caller=...`). An IPv4 address that, in each of the
  latest 3 summaries in a row, made 200 or more calls a minute (over all
  of its buckets) with 2% or more of them refused is blocked. The
  busiest ordinary visitors reach about 250 a minute without being
  refused.
- **Never blocked**, only logged and reported: IPv6 callers, which api-v2
  counts as a /56 that may be many people; UW-Madison's networks (its
  AS59 prefixes, listed with their source in
  `stack-tools/src/abusers/exempt.rs`); loopback, private and Docker
  networks; and the crawlers Google, Bing, Apple and DuckDuckGo publish
  lists of (read daily; while one can't be read, nothing is blocked). Our
  own agents and checks send the check cookie, which passes an automatic
  block (never a block in `MADGRADES_BLOCKED_IPS`); a blocked address
  api-v2 still sees at that rate is reported, since it got past the
  block.
- **Applying it.** The detector writes the blocks to
  `auto-blocked.caddy` in the `blocklist` volume, which the Caddyfile
  imports; Caddy's `--watch` re-reads imported files, so a block applies
  within seconds, with nothing restarted. A blocked visitor gets a 403
  saying where the bulk data and the API are.
- **Expiry.** Each block ends after 24 hours, which Caddy checks itself,
  so it ends even if the detector has stopped. An address that keeps
  going after that is blocked again half an hour later.
- **Seeing them.** Each block, each offender not blocked and why, and each
  block's end go to `docker compose logs abusers`, to `history.log` in the
  volume, and to `MADGRADES_ALERT_URL`. The current ones:
  `docker compose exec abusers madgrades-stack abusers list`.
- **Lifting one:** `docker compose exec abusers madgrades-stack abusers
  release <address>` (or `--all`). The summaries from before stop
  counting for it. Block one by hand for a day, without recreating
  Caddy: `... abusers block <address> --reason "..."` (UW-Madison's and
  local addresses are refused). What the detector
  would do now, changing nothing: `... abusers watch --once --dry-run`.

## Our own traffic

Every agent, script and check that loads madgrades.com or the beta sends the
check cookie, `madgrades_check`, so the rollout report leaves it out. Caddy
logs only whether the cookie was there (`check: yes` in the split log),
never its value or any address.

- Value: the check key (`MADGRADES_CHECK_KEY`, from
  `~/.config/madgrades/check-key`) when you have it, so api-v2 also counts
  the calls apart from visitors'; otherwise any word, such as `agent`. A
  wrong key is an ordinary visitor's call to api-v2.
- Playwright: `context.addCookies([{ name: "madgrades_check", value,
  domain: "madgrades.com", path: "/" }])`, or `checkCookies(baseUrl)` from
  madgrades.com `v2/scripts/check-identity.ts`.
- curl: `curl -b "madgrades_check=$value" ...`; Python:
  `headers={"Cookie": f"madgrades_check={value}"}`.
- A cookie rather than a header, so a browser sends it only to our hosts,
  not to analytics or ads.
