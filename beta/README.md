# Beta

beta.madgrades.com, the public beta of the v2 site, runs on the staging host
beside staging, as its own Compose project, `madgrades-beta`, in
`~/madgrades/beta` (the same clone of this repo staging uses). It reuses
staging's scripts (`compose`, `deploy.sh` and `api-v2.textproto` are links
to `../staging/`), so it deploys and rolls out the same way
([../staging/README.md](../staging/README.md)).

- `images.env` pins beta's api-v2 and site-v2, apart from staging's. Staging
  takes every new build; promoting one to beta is copying its line from
  `../staging/images.env` here and merging that. The timer deploys it within
  five minutes.
- api-v2 is beta's own, with its own `api.sqlite` and course data from
  course-db's releases. It publishes no port and has sign-in off; only the
  site calls it.
- `Caddyfile` is the block the host's Caddy (`~/web/Caddyfile`) serves
  beta.madgrades.com with.
- It can also run on a dedicated host of its own, with that host's Caddy
  in front and limits for 1 vCPU and 1 GB of RAM from `../host/`; see
  [../host/README.md](../host/README.md), which also moves it there from
  the staging host.
- `.env` (mode 600, gitignored) holds `SITE_KEY`, beta's site key in its own
  api-v2, and the optional `UPTIME_ROBOT_API_KEY`.

## Installing on the host

In the clone, after pulling:

```sh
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

Then add `Caddyfile`'s block to `~/web/Caddyfile` and reload the host's Caddy.
