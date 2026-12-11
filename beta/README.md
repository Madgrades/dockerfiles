# Beta

beta.madgrades.com, the public beta of the v2 site, runs on the shared host,
beside the host's other apps. The production server keeps api.madgrades.com
and v1.

## What runs

- `compose.yml`, the `madgrades-beta` Compose project in `~/madgrades/beta`
  (a clone of this repo): api-v2 and site-v2, with CPU and memory limits so
  they can't starve the host's other apps, and opted out of the host's
  Watchtower.
- api-v2 is beta's own, with its own `api.sqlite` and course data from
  course-db's releases in the `madgrades-beta_api-v2-data` volume
  (`api-v2.textproto`). It publishes no port and has sign-in off; only the
  site calls it. It downloads course-db's latest release when it starts and
  checks hourly for new ones.
- `Caddyfile` is the block the host's Caddy (the `web` project in `~/web`)
  serves beta.madgrades.com with. The zone's SSL mode is Flexible, so
  Cloudflare reaches it over HTTP. The block refuses peers that aren't
  Cloudflare, since the host has no Cloudflare-only firewall.
- `.env` (mode 600, gitignored) holds `SITE_KEY`, beta's site key in its own
  api-v2, and the optional `UPTIME_ROBOT_API_KEY`.
- It can also run on a dedicated host of its own, with that host's Caddy
  in front and limits for 1 vCPU and 1 GB of RAM from `../host/`; see
  [../host/README.md](../host/README.md), which also moves it there from
  the shared host.

## Deploying

Beta runs the api-v2 and site-v2 digests `images.env` pins, its own, apart
from production's in `../docker-compose.yml`, so beta can run a newer image
than production. `./compose` reads them from there.

- Deploying to beta is changing a pin in `images.env` to the new image's
  digest, such as `SITE_V2_IMAGE=ghcr.io/madgrades/site-v2:sha-<commit>@sha256:<digest>`,
  and merging that. Production doesn't read `images.env`, so it's
  unchanged.
- Promoting to production, once beta looks right, is copying the digest
  from `images.env` to the same image's pin in `../docker-compose.yml`
  (keep that file's tag, such as `:latest`) and merging that
  ([deploy/README.md](../deploy/README.md)). Beta already runs it, so only
  production changes.
- Dependabot bumps only `../docker-compose.yml`, so a Dependabot PR for
  api-v2 or site-v2 deploys to production alone. To try it on beta first,
  put its digest in `images.env` before merging it.

A systemd user timer runs `deploy.sh` every five minutes. It pulls `main`,
and when the commit changed, it pulls the images and rolls api-v2, then the
site, with `../deploy/rollout.sh`. It never touches production.

A rollout drops no request. It starts a second container with the new
config beside the old one, waits until Docker reports it healthy (each
image's `HEALTHCHECK`: api-v2 has course data; the site's `/healthz` answers
and reaches api-v2), then stops the old one, which stops accepting
connections and finishes its requests in flight within `stop_grace_period`.
Caddy and the site reach a service by its Docker DNS name, which lists both
containers while they overlap, and both try the next address when one
refuses; Caddy also tries a failed request again for up to 5 s
(`lb_try_duration`), and the site retries api-v2's `UNAVAILABLE` for about
3 s. A new container that isn't healthy within 5 minutes is removed, the old
one keeps serving, and the deploy fails and tries again on the next run.
When api-v2 changes, the site rolls too, since it caches API answers by data
version. Why this rather than the docker-rollout plugin, blue and green
services or Caddy retries alone: Madgrades/madgrades.com docs/DECISIONS.md.

When a commit changes `deploy.sh` itself, run `git pull` in the clone first,
then `systemctl --user start madgrades-beta-deploy.service`.

## Installing on the host

As the host's user, who is in the `docker` group and has lingering on
(`loginctl show-user $USER -p Linger`):

```sh
git clone https://github.com/Madgrades/dockerfiles.git ~/madgrades
cd ~/madgrades/beta
(umask 077 && touch .env)
SITE_KEY=unset ./compose pull
# Writes the key straight into .env, never to the screen.
key=$(SITE_KEY=unset ./compose run --rm -T api-v2 site-key create --origin https://beta.madgrades.com 2>/dev/null)
printf 'SITE_KEY=%s\n' "$key" >>.env
./compose up -d
git rev-parse HEAD >.deployed
mkdir -p ~/.config/systemd/user
cp madgrades-beta-deploy.service madgrades-beta-deploy.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now madgrades-beta-deploy.timer
```

Then add `Caddyfile`'s block to `~/web/Caddyfile` and reload Caddy without
restarting it: `docker exec web-caddy-1 caddy reload --config
/etc/caddy/Caddyfile --adapter caddyfile`. Caddy's Caddyfile is a bind-mounted
file, so edit it in place (`>>` or an editor that keeps the file), not with
`sed -i`, which swaps in a new file the container doesn't see. If the mount
is already detached (`ls -i` shows a different inode on the host than in
the container), write the same file into the container too, in place:
`docker exec -i web-caddy-1 sh -c 'cat >/etc/caddy/Caddyfile' <~/web/Caddyfile`,
then reload. Point the `beta` A record at the host, proxied.

## Operating it

- State and logs: `./compose ps`, `./compose logs --tail 100 site`.
- Last deploys: `journalctl --user -u madgrades-beta-deploy.service -n 50`.
- Deploy now: `systemctl --user start madgrades-beta-deploy.service`, or
  `FORCE_DEPLOY=1 ./deploy.sh` for an unchanged commit.
- Don't set `SITE_V2_IMAGE` or `API_V2_IMAGE` by hand to try an image: the
  next deploy rolls back to `images.env`. Pin it there instead.
- Replace a container without dropping requests, such as to clear the
  site's cache: `COMPOSE=./compose ../deploy/rollout.sh --force site`. Not
  `./compose restart`, which takes it down meanwhile.
- Resource use: `docker stats --no-stream`.
