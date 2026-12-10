#!/bin/bash
# Pulls this repo and, when it changed since the last deploy, pulls the images it pins, runs
# migrations, reseeds when the seed data changed, and starts the api and api-v2. A systemd timer runs it
# (deploy/README.md). Fails if any step fails, but always starts the api again so the site
# stays up. FORCE_DEPLOY=1 deploys an unchanged commit; FORCE_SEED=1 also reseeds.
set -euo pipefail
cd "$(dirname "$0")"

# The commit last deployed, so an unchanged repo costs nothing.
DEPLOYED_FILE=.deployed

git pull --ff-only --quiet
COMMIT=$(git rev-parse HEAD)
PREVIOUS=$(cat "$DEPLOYED_FILE" 2>/dev/null || true)
if [ "$PREVIOUS" == "$COMMIT" ] \
  && [ "${FORCE_DEPLOY:-}" != "1" ] && [ "${FORCE_SEED:-}" != "1" ]; then
  exit 0
fi
echo "Deploying $COMMIT"

FETCH_SEED_DATA_CONTAINER=fetch-seed-data

# Prints what usually explains a failed seed.
diagnose() {
  echo "Diagnostics:"
  df -h || true
  free -m || true
  docker compose logs --tail=200 seed elasticsearch || true
}

# Starts the api however the script exits. It doesn't stop anything first: up -d recreates only
# the services whose image or config changed, so the database and Elasticsearch stay up and
# madgrades.com doesn't go down on every deploy.
start_api() {
  status=$?
  echo "Starting api, api-v2, site and proxy..."
  docker compose up -d api api-v2 site proxy
  # The Caddyfile is mounted, not part of the proxy's config, so up -d leaves a
  # changed one unread. Caddy's admin API is off, so restart it to load it.
  if [ -z "$PREVIOUS" ] || ! git diff --quiet "$PREVIOUS" "$COMMIT" -- proxy/Caddyfile; then
    echo "Restarting proxy for its changed Caddyfile..."
    docker compose restart proxy
  fi
  if [ "$status" -ne 0 ]; then
    diagnose
    echo "Deploy failed with exit code $status" >&2
  else
    echo "$COMMIT" >"$DEPLOYED_FILE"
  fi
  exit "$status"
}
trap start_api EXIT

digest() {
  docker inspect --format='{{index .RepoDigests 0}}' "$(docker compose images $FETCH_SEED_DATA_CONTAINER -q)"
}

FETCH_SEED_DATA_DIGEST_CURRENT=$(digest)
echo "Current fetch-seed-data digest: $FETCH_SEED_DATA_DIGEST_CURRENT"

echo "Pulling latest versions..."
docker compose pull

echo "Starting latest fetch-seed-data..."
docker compose up --exit-code-from $FETCH_SEED_DATA_CONTAINER $FETCH_SEED_DATA_CONTAINER

FETCH_SEED_DATA_DIGEST_UPDATED=$(digest)
echo "Updated fetch-seed-data digest: $FETCH_SEED_DATA_DIGEST_UPDATED"

echo "Running migrations..."
docker compose up --exit-code-from migrate migrate

if [ "$FETCH_SEED_DATA_DIGEST_CURRENT" == "$FETCH_SEED_DATA_DIGEST_UPDATED" ] && [ "${FORCE_SEED:-}" != "1" ]; then
  echo "Skipping seed, no new seed data available"
else
  echo "Running seed with new seed data..."
  docker compose up --exit-code-from seed seed
fi
echo "Done"
