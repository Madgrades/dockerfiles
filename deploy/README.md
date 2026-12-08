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
  reseeds when the seed data's image changed, and restarts the api. An
  unchanged commit does nothing.
- Course data for v2 doesn't need a deploy: v2 checks course-db's releases
  hourly and swaps new data in itself.
- Rolling back is reverting the PR on `main`.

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
