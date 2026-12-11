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
  start. Staging rolls instead (`rollout.sh`, staging/README.md), and
  api-v2 will too here once `rollout.sh` is checked against this server's
  older Docker Compose (Madgrades/dockerfiles#36).
- Course data for v2 doesn't need a deploy: v2 checks course-db's releases
  hourly and swaps new data in itself.
- Rolling back is reverting the PR on `main`.
- Staging, staging.madgrades.com, runs on its own host from `staging/`, at
  the api-v2 and site-v2 digests `staging/images.env` pins, and deploys
  itself the same way ([staging/README.md](../staging/README.md)). Its pins
  are its own, so a new api-v2 or site-v2 goes to staging first: change
  `staging/images.env`, then promote it here by copying that digest to the
  image's pin in `docker-compose.yml`. Production never reads
  `staging/images.env`.
- The public beta, beta.madgrades.com, runs beside staging on the staging
  host from `beta/`, at its own pins in `beta/images.env`
  ([beta/README.md](../beta/README.md)). It can move to a dedicated host
  of its own, which `bootstrap-host.sh` prepares
  ([host/README.md](../host/README.md)).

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
