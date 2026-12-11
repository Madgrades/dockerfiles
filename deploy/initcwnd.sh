#!/bin/bash
# Raises the initial TCP congestion and receive windows on the default
# routes, so a new connection can send a whole page (about 56 KB at 40
# packets) in its first round trip instead of 14 KB. Cloudflare usually
# opens a new connection to the origin, so without this a 64 KB page
# waits about three extra origin round trips in slow start.
#
# Safe to run any number of times: routes that already have the window
# are left alone. DHCP renewals re-add the route without it, which is
# why madgrades-initcwnd.timer runs this every few minutes.
set -euo pipefail

window=${INITCWND:-40}

for family in -4 -6; do
  while IFS= read -r route; do
    [[ -n $route ]] || continue
    if [[ $route == *"initcwnd $window "* || $route == *"initcwnd $window" ]] &&
       [[ $route == *"initrwnd $window"* ]]; then
      continue
    fi
    # Drop any old values, then set ours on the same route.
    base=$(sed -E 's/ init(c|r)wnd [0-9]+//g' <<<"$route")
    # shellcheck disable=SC2086 # the route is a list of ip(8) arguments
    ip "$family" route change $base initcwnd "$window" initrwnd "$window"
    echo "set initcwnd/initrwnd $window on: $base"
  done < <(ip "$family" route show default)
done
