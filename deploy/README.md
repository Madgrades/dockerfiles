# Deploying

Production pulls its deploys. GitHub has no access to the server: no SSH
key, no secrets, no workflow that reaches it.

## How it works

- `docker-compose.yml` pins every image by digest, next to the tag it
  tracks, such as `ghcr.io/madgrades/api.madgrades.com:latest@sha256:...`.
  The commit on `main` is the whole deployed state.
- Dependabot opens a PR when a tracked tag points at a new digest, or a
  dependency has a new minor version. Merging the PR is the deploy.
- A systemd timer on the server runs `deploy.sh` every five minutes. It
  pulls `main` over HTTPS, and when the commit differs from the last one it
  deployed (kept in `.deployed`), it pulls the images, runs migrations,
  reseeds when the seed data's image changed, and restarts the api, api-v2
  and the proxy. An unchanged commit does nothing.
- The proxy (Caddy, `proxy/Caddyfile`) is the only service on the public
  port. It routes each host Cloudflare sends to its service and refuses
  others with 421, and it sets `X-Forwarded-For` to the visitor's address
  from `CF-Connecting-IP`, so the services' rate limits count visitors.
- `deploy.sh` runs from the checkout it pulls, but bash keeps running the
  copy it started with. When a commit changes `deploy.sh` itself, pull on
  the server first, then start `madgrades-deploy.service`.
- Here `deploy.sh` still replaces api-v2 by recreating it, so the public
  API refuses connections for the second or two the new container takes to
  start. Beta rolls instead (`rollout.sh`, beta/README.md), and
  api-v2 will too here once `rollout.sh` is checked against this server's
  older Docker Compose (Madgrades/dockerfiles#36).
- Course data for v2 doesn't need a deploy: v2 checks course-db's releases
  hourly and swaps new data in itself.
- Rolling back is reverting the PR on `main`.
- The public beta, beta.madgrades.com, runs on a separate host from `beta/`,
  at the api-v2 and site-v2 digests `beta/images.env` pins, and deploys
  itself the same way ([beta/README.md](../beta/README.md)). Its pins are
  its own, so a new api-v2 or site-v2 goes to beta first: change
  `beta/images.env`, then promote it here by copying that digest to the
  image's pin in `docker-compose.yml`. Production never reads
  `beta/images.env`. Beta can move to a dedicated host of its own, which
  `bootstrap-host.sh` prepares ([host/README.md](../host/README.md)).

## Installing on the server

As a user with sudo, with the repo checked out at
`/home/madgrades/dockerfiles` and owned by the `madgrades` user, who is in
the `docker` group:

```sh
sudo -u madgrades git -C /home/madgrades/dockerfiles remote set-url origin https://github.com/Madgrades/dockerfiles.git
sudo -u madgrades git -C /home/madgrades/dockerfiles rev-parse HEAD | sudo -u madgrades tee /home/madgrades/dockerfiles/.deployed
sudo cp /home/madgrades/dockerfiles/deploy/madgrades-deploy.service /home/madgrades/dockerfiles/deploy/madgrades-deploy.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now madgrades-deploy.timer
```

The second line records the running commit as deployed, so the first run
doesn't restart anything.

## Operating it

- See the last runs: `journalctl -u madgrades-deploy.service -n 100`.
- Deploy now: `sudo systemctl start madgrades-deploy.service`.
- Redeploy the same commit: `sudo -u madgrades FORCE_DEPLOY=1 ./deploy.sh`,
  or reseed with `FORCE_SEED=1`.

## Firewall

The site is served through Cloudflare, so only Cloudflare's ranges may open
connections to ports 80 and 443; SSH is unaffected. `firewall.sh` builds the
rules in Docker's `DOCKER-USER` chain (published ports are forwarded, not
delivered to the host) and in `INPUT` for IPv6, which Docker serves through a
proxy on the host. `madgrades-firewall.service` applies them at boot and again
whenever Docker restarts. To install, with Cloudflare's current ranges:

```sh
sudo install -d /etc/madgrades/cloudflare
curl -fsS https://www.cloudflare.com/ips-v4 | sudo tee /etc/madgrades/cloudflare/ips-v4
curl -fsS https://www.cloudflare.com/ips-v6 | sudo tee /etc/madgrades/cloudflare/ips-v6
sudo install -m 755 /home/madgrades/dockerfiles/deploy/firewall.sh /usr/local/sbin/madgrades-firewall
sudo cp /home/madgrades/dockerfiles/deploy/madgrades-firewall.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now madgrades-firewall.service
```

Cloudflare rarely changes its ranges; when it does, rerun the two `curl`
lines and `sudo systemctl restart madgrades-firewall.service`.

## On the shared host

Production can also run on the shared host, beside the sites its own Caddy
serves, from a clone of this repo at `~/madgrades`. It runs the same root
`docker-compose.yml` and `deploy.sh`, with `shared-host/compose.yml` layered
over them: the proxy publishes no port and joins the host's `web_default`
network, MariaDB and Elasticsearch are pinned by digest, watchtower leaves
the containers alone, and each has a memory limit. Its `.env` is production's,
with these two lines:

```sh
COMPOSE_PROJECT_NAME=madgrades-prod
COMPOSE_FILE=docker-compose.yml:shared-host/compose.yml
```

The host's Caddy serves api.madgrades.com and www.madgrades.com with the
block in `shared-host/Caddyfile`, pasted into `~/web/Caddyfile` there.

The deploy timer is a user timer, as beta's is:

```sh
mkdir -p ~/.config/systemd/user
cp ~/madgrades/shared-host/madgrades-prod-deploy.service ~/madgrades/shared-host/madgrades-prod-deploy.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now madgrades-prod-deploy.timer
```

Install it only once the host serves api.madgrades.com, and turn off the
production server's timer at the same time
(`sudo systemctl disable --now madgrades-deploy.timer`), so one host
deploys at a time.
