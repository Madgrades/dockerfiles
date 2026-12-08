#!/bin/bash
# Deploys the staging stack on the staging host. Pulls this repo and, when it
# changed since the last deploy, pulls the pinned images and starts what
# changed. A systemd user timer runs it (README.md). FORCE_DEPLOY=1 deploys an
# unchanged commit. It never touches production: that is ../deploy.sh on the
# production server.
set -euo pipefail
cd "$(dirname "$0")"

# The commit last deployed, so an unchanged repo costs nothing.
DEPLOYED_FILE=.deployed

git pull --ff-only --quiet
COMMIT=$(git rev-parse HEAD)
if [ "$(cat "$DEPLOYED_FILE" 2>/dev/null)" == "$COMMIT" ] && [ "${FORCE_DEPLOY:-}" != "1" ]; then
  exit 0
fi
echo "Deploying $COMMIT"

./compose pull --quiet
API_BEFORE=$(./compose ps -q api-v2)
./compose up -d --remove-orphans
# The site caches API answers in memory by data version only, so a new api-v2
# alone would leave stale pages until the data changes.
if [ "$(./compose ps -q api-v2)" != "$API_BEFORE" ]; then
  echo "api-v2 changed, restarting the site..."
  ./compose restart site
fi
echo "$COMMIT" >"$DEPLOYED_FILE"
echo "Done"
