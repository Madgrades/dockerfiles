# A dedicated host

How to run the v2 stack on a host of its own, one that runs only Madgrades:
a small VPS with 1 vCPU, 1 GB of RAM and a 25 GB disk, on Debian 13
(trixie) or, failing that, Debian 12 (bookworm). It serves
beta.madgrades.com first, and is meant to take api.madgrades.com and
madgrades.com later.

It reuses `../beta/` as it is: the same `compose.yml`, pins, deploy script
and timer the shared host runs. What a dedicated host adds lives
here:

- `compose.yml`, the `madgrades-host` Compose project: Caddy on port 80,
  the only published port. Its network is named `web_default`, like the
  shared host's Caddy network, so `../beta/compose.yml` joins it unchanged.
- `Caddyfile`: global options, then every block mounted under
  `/etc/caddy/sites/`. Beta's is `../beta/Caddyfile`, the same block the
  shared host serves, with its Cloudflare-only peer check, X-Forwarded-For
  from CF-Connecting-IP, compression, noindex header and retries during a
  rollout.
- `beta.yml`: CPU and memory limits for 1 vCPU and 1 GB, layered over
  `../beta/compose.yml` by naming it in `COMPOSE_FILE` in beta's `.env` on
  this host only. Without it, `compose.yml`'s `cpus: 1.5` is more than the
  host has, and Docker refuses to start the containers.
- `../deploy/bootstrap-host.sh` prepares the bare VPS.

On the shared host nothing changes: it doesn't read `host/`, and its
beta `.env` has no `COMPOSE_FILE`.

## Memory on 1 GB

| What | In use | Limit |
| --- | --- | --- |
| api-v2 | about 30 MB of its own, plus its SQLite files' cache | 640 MB |
| site | about 60 to 100 MB; two for a moment during a rollout | 256 MB |
| Caddy | about 30 MB | 128 MB |
| dockerd, containerd, the system | about 150 to 200 MB | none |

A container's limit counts the page cache its files fill, and at the limit
the kernel drops cache instead of killing anything. So api-v2's limit leaves
it room to keep its SQLite files cached, and the limits add up to more than
the RAM on purpose: they stop a runaway, not normal use. Behind them is the
2 GB swap file with `vm.swappiness=10`, so the kernel swaps only under real
pressure, such as api-v2 unpacking and redacting a new course-db release.
Docker lets each container swap as much again as its limit.

## 1. Create and bootstrap the host

Create the VPS with Debian 13 (or 12) and your SSH key for root. Add no
AAAA record anywhere for it: Cloudflare reaches it over IPv4, and Caddy's
peer check sees IPv6 connections as coming from Docker's proxy, not from
Cloudflare.

As root on the host, one command:

```sh
curl -fsSLo bootstrap-host.sh https://raw.githubusercontent.com/Madgrades/dockerfiles/main/deploy/bootstrap-host.sh && bash bootstrap-host.sh
```

It's safe to run again; it changes only what isn't set up yet. It:

- installs Docker Engine and the compose plugin from Docker's apt repo for
  Debian, without recommended packages, and caps each container's logs at
  3 x 10 MB (`/etc/docker/daemon.json`);
- creates the `madgrades` user (`DEPLOY_USER=` to change it) in the
  `docker` group, with lingering on so its timers run without a login,
  copies root's `authorized_keys` to it, and clones this repo to
  `~madgrades/madgrades`;
- adds the 2 GB swap file `/swapfile` and `vm.swappiness=10`
  (`/etc/sysctl.d/90-madgrades.conf`);
- turns on unattended upgrades from Debian's security archive and point
  releases (`/etc/apt/apt.conf.d/20auto-upgrades`); Docker's own packages
  aren't upgraded unattended, since that restarts every container;
- lets only Cloudflare's ranges reach ports 80 and 443, with
  `../deploy/firewall.sh` and `madgrades-firewall.service`
  ([../deploy/README.md](../deploy/README.md#firewall)), from ranges it
  fetches and checks; SSH stays open;
- turns off SSH password and keyboard-interactive logins and root password
  logins (`/etc/ssh/sshd_config.d/10-madgrades.conf`), but only once root or
  the deploy user has a key, so it can't lock you out;
- sets the timezone to UTC and keeps a persistent journal capped at 200 MB
  (`/etc/systemd/journald.conf.d/90-madgrades.conf`).

To keep the idle footprint small it also purges, when the image has them:
`rsyslog` (journald keeps the same logs), `snapd`, `packagekit`,
`modemmanager`, `udisks2` and `multipath-tools`. Debian's cloud images ship
few of these; the list catches the ones some providers add.

It leaves alone:

- cloud-init. It runs only at boot and keeps no daemon, so it costs no RAM
  while the host runs, and some providers' network setup depends on it at
  every boot. `DISABLE_CLOUD_INIT=1` stops it from the next boot on; use it
  only once you've checked the network config it wrote is in
  `/etc/network/interfaces.d/` or `/etc/systemd/network/` and survives a
  reboot without it.
- `nftables.service`, off by default on Debian. Don't turn it on: its
  `/etc/nftables.conf` starts with `flush ruleset`, which would wipe
  Docker's and the firewall's rules at boot.

Then check, still as root: `swapon --show`, `sysctl vm.swappiness`,
`iptables -S MADGRADES-WEB | head -3`, `iptables -S DOCKER-USER`,
`timedatectl`, `sshd -T | grep -i passwordauthentication`. Log in as
`madgrades` from a second terminal before closing the root session.

## 2. Start Caddy and beta

As `madgrades`:

```sh
cd ~/madgrades
docker compose -f host/compose.yml up -d
cd beta
(umask 077 && touch .env)
# This host's limits (host/beta.yml), for ./compose and deploy.sh alike.
printf 'COMPOSE_FILE=compose.yml:../host/beta.yml\n' >>.env
SITE_KEY=unset ./compose pull
# Writes the key straight into .env, never to the screen.
key=$(SITE_KEY=unset ./compose run --rm -T api-v2 site-key create --origin https://beta.madgrades.com 2>/dev/null)
printf 'SITE_KEY=%s\n' "$key" >>.env
unset key
./compose up -d
git rev-parse HEAD >.deployed
```

The new api-v2 has its own `api.sqlite`, which holds only this key, and
downloads course-db's latest release itself when it starts, so there's no
data to copy from the old host.

The optional `UPTIME_ROBOT_API_KEY` can go across without being shown, from
a machine that can reach both hosts:

```sh
ssh <old-host> "grep '^UPTIME_ROBOT_API_KEY=' madgrades/beta/.env" | ssh madgrades@<host> 'cat >>madgrades/beta/.env'
```

then `./compose up -d` on the new host.

## 3. Install the deploy timer

```sh
cd ~/madgrades/beta
mkdir -p ~/.config/systemd/user
cp madgrades-beta-deploy.service madgrades-beta-deploy.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now madgrades-beta-deploy.timer
systemctl --user list-timers
```

From here it deploys beta's pins within five minutes of a merge, as on the
shared host ([../beta/README.md](../beta/README.md#deploying)).

## 4. Verify on the host

- `./compose ps`: api-v2 and site `healthy`. api-v2 turns healthy once it
  has course data, which takes a few minutes on the first start.
- Through Caddy, from inside its container, which the peer check lets in:

  ```sh
  docker compose -f ~/madgrades/host/compose.yml exec caddy \
    wget -qS -O /dev/null --header 'Host: beta.madgrades.com' --header 'Accept-Encoding: gzip' http://127.0.0.1/
  ```

  Expect `200`, `X-Robots-Tag: noindex, nofollow` and
  `Content-Encoding: gzip`. A course or search page is a better test of
  api-v2 than the home page.
- From the host itself, `curl -sI -H 'Host: beta.madgrades.com' http://127.0.0.1/`
  answers `403`: the peer is Docker's gateway, neither Cloudflare nor
  Caddy's own loopback, so the peer check works.
- From any other machine, `curl -m 5 -H 'Host: beta.madgrades.com' http://<host>/`
  times out: the firewall drops whoever isn't Cloudflare.
- `free -m`, `swapon --show` and `docker stats --no-stream`: the
  containers well under their limits, little or no swap used.

## 5. Point beta at the host

In Cloudflare's dashboard, madgrades.com, DNS: edit the `beta` A record's
address to the new host's IPv4 address, keep it Proxied, save. Visitors
only ever see Cloudflare's addresses, so the switch takes effect within
seconds; there's nothing to wait out.

The old host keeps serving beta from its own api-v2 and site until step 7,
so a rollback is putting the old address back.

## 6. Verify publicly

- `curl -sI https://beta.madgrades.com/`: `200`, `x-robots-tag`,
  `content-encoding`, `cf-ray`.
- On the new host, `sudo iptables -L MADGRADES-WEB -v -n | head`: the
  packet counts on Cloudflare's ranges climb as you browse.
- Load a course page, a search and an instructor page in a browser, and
  watch `./compose logs -f site` for errors meanwhile.
- `journalctl --user -u madgrades-beta-deploy.service -n 20` after the next
  merge: the timer deployed it.
- UptimeRobot's beta monitor stays up.

## 7. Remove beta from the shared host

After a day or so without trouble, as the shared host's user:

```sh
systemctl --user disable --now madgrades-beta-deploy.timer
rm ~/.config/systemd/user/madgrades-beta-deploy.service ~/.config/systemd/user/madgrades-beta-deploy.timer
systemctl --user daemon-reload
cd ~/madgrades/beta
SITE_KEY=unset ./compose down
rm .env .deployed
```

Then remove the `http://beta.madgrades.com` block from `~/web/Caddyfile`,
editing the file in place, and reload that Caddy as
[../beta/README.md](../beta/README.md#installing-on-the-host)
describes. Once nothing else runs from it, `rm -rf ~/madgrades` removes the
clone. `down` keeps the
`madgrades-beta_api-v2-data` volume; once sure, `docker volume rm
madgrades-beta_api-v2-data` frees its course data.

## Operating it

- Beta: as on the shared host ([../beta/README.md](../beta/README.md)), from
  `~/madgrades/beta`.
- Caddy: `docker compose -f ~/madgrades/host/compose.yml logs --tail 100`.
  Its admin API is off, and the Caddyfiles are mounted file by file, which
  a `git pull` replaces with new files the container doesn't see. So after
  a merge that changes `host/Caddyfile`, `beta/Caddyfile` or
  `host/compose.yml`, run `docker compose -f ~/madgrades/host/compose.yml up -d`
  and `docker compose -f ~/madgrades/host/compose.yml restart caddy`, which
  drops requests for about a second. The deploy timer doesn't do this.
- Cloudflare's ranges: rerun the bootstrap, or the two `curl` lines in
  [../deploy/README.md](../deploy/README.md#firewall) and
  `sudo systemctl restart madgrades-firewall.service`.

## Resizing to 2 GB

When the host needs it (sustained swap use in `free -m` or `vmstat 5`, or
api-v2 near its limit in `docker stats`):

1. Resize the VPS in the provider's panel to the 2 GB plan, keeping the
   disk, or growing it if the plan includes more. That powers it off for a
   minute or two; Cloudflare answers errors meanwhile.
2. After it boots, check `free -m` and `swapon --show`. Keep the swap file
   and swappiness as they are. If the disk grew, check `df -h /`; Debian's
   cloud images grow the root partition at boot.
3. Raise the limits in `beta.yml` (api-v2 to about 1.25 GB, the site to
   384 MB) in a PR. With 2 vCPUs, also drop its `cpus:` lines to go back to
   `../beta/compose.yml`'s. The next deploy rolls both services onto the
   new limits without dropping a request.

## Later: api.madgrades.com

Moving the public API here means this host's api-v2 serves
api.madgrades.com, while the Rails v1 API stays on the legacy production
host for now. This is a plan, not something in the repo yet.

- api-v2 forwards `/v1` to the Rails API at `v1_uri`
  (`../api-v2/config.textproto`), today `http://api:3000` inside the
  production stack. Here it would be an HTTPS origin on the legacy host,
  such as `https://<legacy-v1-origin>`, a proxied Cloudflare hostname, since
  the legacy host's firewall lets only Cloudflare reach its web ports.
- The legacy host's Caddy (`../proxy/Caddyfile`) would get a block for
  that hostname that forwards to the Rails API only when a shared-secret
  header matches, such as `X-Madgrades-Upstream-Secret`, and answers 403
  otherwise. api-v2 would need a config field to send that header with
  each forwarded request, its value read from the environment (from `.env`
  on each host, minted with `openssl rand -hex 32` straight into both files,
  never printed). That field doesn't exist yet in api-v2.
- The secret mustn't cross the internet in clear text, but the zone's SSL
  mode is Flexible, so Cloudflare reaches origins over HTTP. That hostname
  needs Full (strict) through a Cloudflare configuration rule, and the
  legacy Caddy a Cloudflare Origin CA certificate for it.
- Rate limits: the legacy host sees CF-Connecting-IP as this host's
  address, not the visitor's. Its block would trust the X-Forwarded-For
  api-v2 sends, only on requests carrying the right secret, so the Rails
  API counts visitors.
- The cut-over itself mirrors beta's: give this host's api-v2 production's
  config and data (sign-in, the GitHub app, `api.sqlite` with users' keys,
  which do need copying, with writes paused), add its block under
  `/etc/caddy/sites/`, verify through Caddy on the host, then switch the
  `api` A record. madgrades.com follows the same way once v2 launches.
