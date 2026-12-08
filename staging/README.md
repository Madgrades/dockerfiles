# Staging

staging.madgrades.com, the v2 site while it's tried out, runs on the staging
host, dev.keenant.com (OVH, Virginia), beside the host's other apps. The
production server keeps api.madgrades.com and v1.

## What runs

- `compose.yml`, the `madgrades-staging` Compose project in
  `~/madgrades/staging` (a clone of this repo): api-v2 and site-v2, with CPU
  and memory limits so they can't starve the host's other apps, and opted
  out of the host's Watchtower.
- api-v2 is staging's own, with its own `api.sqlite` and course data in the
  `madgrades-staging_api-v2-data` volume (`api-v2.textproto`). It publishes
  no port and has sign-in off; only the site calls it. It downloads
  course-db's latest release when it starts and checks hourly for new ones.
- The host's Caddy (the `web` project in `~/web`) serves the site with the
  block in `Caddyfile`. The zone's SSL mode is Flexible, so Cloudflare
  reaches it over HTTP. The block refuses peers that aren't Cloudflare, since
  the host has no Cloudflare-only firewall.
- `.env` (mode 600, gitignored) holds `SITE_KEY`, staging's site key in
  this api-v2, and the optional `UPTIME_ROBOT_API_KEY` and
  `MADGRADES_GITHUB_TOKEN`.

## Deploying

Staging runs the api-v2 and site-v2 digests `../docker-compose.yml` pins:
`./compose` reads them from there. A merged pin deploys to production's
api.madgrades.com and to staging. A systemd user timer runs `deploy.sh` every
five minutes. It pulls `main`, and when the commit changed, it pulls the
images and starts whatever changed, then restarts the site if api-v2 changed
(the site caches API answers by data version). It never touches
production.

When a commit changes `deploy.sh` itself, run `git pull` in the clone first,
then `systemctl --user start madgrades-staging-deploy.service`.

## Installing on the host

As the host's user, who is in the `docker` group and has lingering on
(`loginctl show-user $USER -p Linger`):

```sh
git clone https://github.com/Madgrades/dockerfiles.git ~/madgrades
cd ~/madgrades/staging
(umask 077 && touch .env)
SITE_KEY=unset ./compose pull
# Writes the key straight into .env, never to the screen.
key=$(SITE_KEY=unset ./compose run --rm -T api-v2 site-key create --origin https://staging.madgrades.com 2>/dev/null)
printf 'SITE_KEY=%s\n' "$key" >>.env
./compose up -d
git rev-parse HEAD >.deployed
mkdir -p ~/.config/systemd/user
cp madgrades-staging-deploy.service madgrades-staging-deploy.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now madgrades-staging-deploy.timer
```

Then add `Caddyfile`'s block to `~/web/Caddyfile` and reload Caddy without
restarting it: `docker exec web-caddy-1 caddy reload --config
/etc/caddy/Caddyfile --adapter caddyfile`. Caddy's Caddyfile is a bind-mounted
file, so edit it in place (`>>` or an editor that keeps the file), not with
`sed -i`, which swaps in a new file the container doesn't see. Point the
`staging` A record at the host, proxied.

## Operating it

- State and logs: `./compose ps`, `./compose logs --tail 100 site`.
- Last deploys: `journalctl --user -u madgrades-staging-deploy.service -n 50`.
- Deploy now: `systemctl --user start madgrades-staging-deploy.service`, or
  `FORCE_DEPLOY=1 ./deploy.sh` for an unchanged commit.
- Resource use: `docker stats --no-stream`.
