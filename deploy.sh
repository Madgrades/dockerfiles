#!/bin/bash
# Pulls the latest images, runs migrations, reseeds when the seed data changed, and starts the api.
# Fails if any step fails, but always starts the api again so the site stays up.
set -euo pipefail

FETCH_SEED_DATA_CONTAINER=fetch-seed-data

# Prints what usually explains a failed seed.
diagnose() {
  echo "::group::Diagnostics"
  df -h || true
  free -m || true
  docker compose logs --tail=200 seed elasticsearch || true
  echo "::endgroup::"
}

# Starts the api however the script exits.
start_api() {
  status=$?
  echo "Stopping containers..."
  docker compose stop || true
  echo "Starting api..."
  docker compose up -d api
  if [ "$status" -ne 0 ]; then
    diagnose
    echo "Deploy failed with exit code $status" >&2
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
