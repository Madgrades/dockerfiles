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

## Caddy serves HTTP only (2026-12)

TLS ends at the CDN in front of every deployment, so Caddy publishes one
HTTP port and needs no certificates. It reloads its Caddyfile with
`--watch`, which drops no request, so no deploy step restarts it.
