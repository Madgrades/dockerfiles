#!/bin/bash
# Replaces a Compose service's container without dropping a request. It
# starts a second container with the service's current config beside the
# old one, waits until Docker reports the new one healthy (the image's
# HEALTHCHECK), then stops the old one, which stops accepting connections and
# finishes its requests in flight within the service's stop_grace_period.
# Clients reach the service by its Docker DNS name, which lists both
# containers while they overlap, and Caddy (Go) and the site (Node) try the
# next address when one refuses. These are the steps of the docker-rollout
# plugin (github.com/wowu/docker-rollout), kept here so the hosts need no
# plugin installed.
#
# Usage: rollout.sh [--force] SERVICE
#
# It runs `docker compose` in the current directory, or the command in
# $COMPOSE, such as staging's `./compose`. It does nothing when the running
# container already has the service's current config, unless --force. When
# the new container isn't healthy within $ROLLOUT_TIMEOUT seconds (default
# 300), it removes it, the old one keeps serving, and it exits 1. An image
# without a healthcheck counts as healthy once it has run for 10 seconds.
set -euo pipefail

force=0
if [ "${1:-}" = "--force" ]; then
  force=1
  shift
fi
service=${1:?usage: rollout.sh [--force] SERVICE}
timeout=${ROLLOUT_TIMEOUT:-300}
read -r -a compose <<<"${COMPOSE:-docker compose}"

mapfile -t old < <("${compose[@]}" ps -q "$service")
if [ "${#old[@]}" -eq 0 ]; then
  echo "$service isn't running; starting it"
  "${compose[@]}" up -d --no-deps "$service"
  exit 0
fi

# Compose labels each container with the hash of the config it was made
# from, so an unchanged service needs nothing.
want=$("${compose[@]}" config --hash "$service" | awk '{print $2}')
changed=$force
for id in "${old[@]}"; do
  have=$(docker inspect -f '{{index .Config.Labels "com.docker.compose.config-hash"}}' "$id")
  if [ "$have" != "$want" ]; then
    changed=1
  fi
done
if [ "$changed" -eq 0 ]; then
  echo "$service is up to date"
  exit 0
fi

echo "Rolling $service: starting a new container beside ${old[*]}"
"${compose[@]}" up -d --no-deps --no-recreate --scale "$service=$((${#old[@]} + 1))" "$service"
mapfile -t new < <("${compose[@]}" ps -q "$service" | grep -v -x -F -f <(printf '%s\n' "${old[@]}"))
if [ "${#new[@]}" -ne 1 ]; then
  echo "Expected one new $service container, found: ${new[*]}" >&2
  exit 1
fi

# Removes the new container and leaves the old one serving.
give_up() {
  echo "$1; keeping ${old[*]}" >&2
  docker logs --tail 50 "${new[0]}" >&2 || true
  docker rm -f "${new[0]}" >/dev/null
  exit 1
}

started=$SECONDS
deadline=$((started + timeout))
while true; do
  health=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}' "${new[0]}")
  case $health in
  healthy) break ;;
  none)
    # An image from before the healthchecks: trust it once it has run a few
    # seconds, which is what deploys did before.
    if [ "$SECONDS" -ge "$((started + 10))" ]; then
      echo "The new $service container has no healthcheck; it has run 10s" >&2
      break
    fi
    ;;
  unhealthy) give_up "The new $service container is unhealthy" ;;
  esac
  if [ "$(docker inspect -f '{{.State.Running}}' "${new[0]}")" != true ]; then
    give_up "The new $service container stopped"
  fi
  if [ "$SECONDS" -ge "$deadline" ]; then
    give_up "The new $service container wasn't healthy within ${timeout}s"
  fi
  sleep 1
done

echo "${new[0]} is healthy; stopping ${old[*]}"
# docker stop waits up to the stop_grace_period Compose set on the container.
docker stop "${old[@]}" >/dev/null
docker rm "${old[@]}" >/dev/null
echo "Rolled $service"
