#!/bin/bash
# Legacy layout, kept only until every deployment runs compose.yml with its
# deployer container (README.md). Pulls this repo and, when it changed since
# the last deploy, pulls the images docker-compose.yml pins, runs migrations,
# reseeds when the seed data changed, and starts the api and api-v2. Fails if
# any step fails, but always starts the api again so the site stays up.
# FORCE_DEPLOY=1 deploys an unchanged commit; FORCE_SEED=1 also reseeds.
set -euo pipefail
cd "$(dirname "$0")"

# The commit last deployed, so an unchanged repo costs nothing.
DEPLOYED_FILE=.deployed

git pull --ff-only --quiet

# The proxy mounts proxy/Caddyfile, so up -d doesn't notice a change to it, and
# Caddy's admin API is off, so it can't reload. Restart it whenever the file
# differs from the one it last loaded, even when nothing else changed.
CADDYFILE_LOADED=.proxy-caddyfile
caddyfile_hash=$(sha256sum proxy/Caddyfile | cut -d' ' -f1)
if [ "$(cat "$CADDYFILE_LOADED" 2>/dev/null)" != "$caddyfile_hash" ]; then
  echo "Restarting proxy for its changed Caddyfile..."
  docker compose up -d --no-deps proxy
  docker compose restart proxy
  echo "$caddyfile_hash" >"$CADDYFILE_LOADED"
fi

COMMIT=$(git rev-parse HEAD)
if [ "$(cat "$DEPLOYED_FILE" 2>/dev/null)" == "$COMMIT" ] \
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
  echo "Starting api, api-v2 and proxy..."
  docker compose up -d --remove-orphans api api-v2 proxy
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
