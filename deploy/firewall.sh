#!/bin/bash
# Lets only Cloudflare open connections to the web ports, since the site is
# served through Cloudflare and anything reaching the server directly could
# skip its protections and choose the client address v2's rate limits count.
# SSH is untouched. Run by madgrades-firewall.service at boot and whenever
# Docker restarts; running it again replaces the rules it made.
#
# Published container ports are forwarded, so their rules go in DOCKER-USER,
# the chain Docker leaves to the administrator. Docker serves IPv6 through a
# proxy on the host, so IPv6 rules go in INPUT.
set -euo pipefail

RANGES=/etc/madgrades/cloudflare
EXTERNAL=$(ip -o route get 1.1.1.1 | grep -o 'dev [^ ]*' | cut -d' ' -f2)

# Builds chain $2 for the command $1: return for each of Cloudflare's
# ranges in file $3, drop the rest.
cloudflare_only() {
  local tables=$1 chain=$2 ranges=$3
  "$tables" -N "$chain" 2>/dev/null || "$tables" -F "$chain"
  while read -r range; do
    [[ -n $range ]] && "$tables" -A "$chain" -s "$range" -j RETURN
  done <"$ranges"
  "$tables" -A "$chain" -j DROP
}

# Adds rule "$@" to the start of its chain unless it's there already.
ensure() {
  local tables=$1 chain=$3
  shift 3
  "$tables" -C "$chain" "$@" 2>/dev/null || "$tables" -I "$chain" "$@"
}

cloudflare_only iptables MADGRADES-WEB "$RANGES/ips-v4"
cloudflare_only ip6tables MADGRADES-WEB "$RANGES/ips-v6"

iptables -N DOCKER-USER 2>/dev/null || true
for port in 80 443; do
  # New connections from outside only: replies to the containers' own
  # outbound requests are in the REPLY direction and pass.
  ensure iptables -A DOCKER-USER -i "$EXTERNAL" -p tcp -m conntrack \
    --ctorigdstport "$port" --ctdir ORIGINAL -j MADGRADES-WEB
  ensure iptables -A INPUT -i "$EXTERNAL" -p tcp --dport "$port" -j MADGRADES-WEB
  ensure ip6tables -A INPUT -i "$EXTERNAL" -p tcp --dport "$port" -j MADGRADES-WEB
done
