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
# api-v2 and the site roll (../deploy/rollout.sh): each new container starts
# beside the old one, which stops once the new one is healthy, so a deploy
# drops no request.
export COMPOSE=./compose
API_BEFORE=$(./compose ps -q api-v2)
../deploy/rollout.sh api-v2
# The site caches API answers in memory by data version only, so a new api-v2
# also gets a new site, or pages stay stale until the data changes.
SITE_FORCE=()
if [ "$(./compose ps -q api-v2)" != "$API_BEFORE" ]; then
  SITE_FORCE=(--force)
fi
../deploy/rollout.sh "${SITE_FORCE[@]}" site
# Anything else, such as a removed service. The rolled ones are current.
./compose up -d --remove-orphans
echo "$COMMIT" >"$DEPLOYED_FILE"
echo "Done"
