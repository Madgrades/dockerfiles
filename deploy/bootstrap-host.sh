#!/bin/bash
# Prepares a fresh Debian 13 (trixie) or 12 (bookworm) VPS to run Madgrades
# stacks from this repo, such as beta/ with host/'s Caddy in front
# (host/README.md). Run it once as root; running it again changes only what
# isn't set up yet. It:
#
# - installs Docker Engine and the compose plugin from Docker's apt repo;
# - creates the deploy user (DEPLOY_USER, default madgrades) in the docker
#   group, with lingering on for its systemd user timers, gives it root's SSH
#   keys, and clones this repo to ~/madgrades as it;
# - adds a 2 GB swap file with vm.swappiness=10;
# - turns on unattended security upgrades;
# - lets only Cloudflare reach ports 80 and 443 (firewall.sh); SSH stays open;
# - turns off SSH password logins, once a key can log in;
# - sets the timezone to UTC, caps the journal and Docker's container logs;
# - removes packages a small server doesn't need (MINIMIZE below).
#
# Usage: bootstrap-host.sh
#   DEPLOY_USER=name     the deploy user (default madgrades)
#   DISABLE_CLOUD_INIT=1 also stop cloud-init running at boot (README.md)
#
# In a container (a dry run) it writes every file but skips what needs a
# real kernel or systemd: swapon, sysctl, the firewall rules, starting
# services, sshd reloads and loginctl.
#
# Exits 0 when done, 1 when a step failed, 2 when it can't run here.
set -euo pipefail

DEPLOY_USER=${DEPLOY_USER:-madgrades}
REPO_URL=https://github.com/Madgrades/dockerfiles.git
SWAP_FILE=/swapfile
SWAP_SIZE=2G
# Installed nowhere here, and purged when the image has them: daemons or
# timers that cost memory or disk and do nothing for this server. journald
# keeps the logs rsyslog would duplicate.
MINIMIZE=(rsyslog snapd packagekit modemmanager udisks2 multipath-tools)

log() { printf '==> %s\n' "$*"; }

if [[ $EUID -ne 0 ]]; then
  echo "Run as root: sudo bash $0" >&2
  exit 2
fi
# shellcheck source=/dev/null # the host's, not this repo's
. /etc/os-release
if [[ $ID != debian || ! $VERSION_CODENAME =~ ^(trixie|bookworm)$ ]]; then
  echo "Expected Debian 13 (trixie) or 12 (bookworm), found $PRETTY_NAME" >&2
  exit 2
fi

exec 9>/run/madgrades-bootstrap.lock
flock -n 9 || { echo "Another bootstrap is running" >&2; exit 2; }

# A container has no systemd as PID 1 and no say over the kernel.
in_container() {
  [[ -f /.dockerenv || -f /run/.containerenv ]] || [[ ! -d /run/systemd/system ]]
}
skip() { log "skipped in a container: $*"; }

export DEBIAN_FRONTEND=noninteractive
APT_INSTALL=(apt-get install -y --no-install-recommends)

log "Base packages"
apt-get update -q
"${APT_INSTALL[@]}" ca-certificates curl git iptables iproute2 \
  unattended-upgrades tzdata
mapfile -t installed < <(dpkg-query -W -f '${db:Status-Abbrev} ${Package}\n' "${MINIMIZE[@]}" 2>/dev/null |
  awk '$1 == "ii" {print $2}')
if [[ ${#installed[@]} -gt 0 ]]; then
  log "Removing ${installed[*]}"
  apt-get purge -y "${installed[@]}"
  apt-get autoremove -y --purge
fi

log "Docker Engine from Docker's apt repo"
install -d -m 755 /etc/apt/keyrings
if [[ ! -s /etc/apt/keyrings/docker.asc ]]; then
  curl -fsSL https://download.docker.com/linux/debian/gpg -o /etc/apt/keyrings/docker.asc
  chmod a+r /etc/apt/keyrings/docker.asc
fi
cat >/etc/apt/sources.list.d/docker.sources <<EOF
Types: deb
URIs: https://download.docker.com/linux/debian
Suites: $VERSION_CODENAME
Components: stable
Signed-By: /etc/apt/keyrings/docker.asc
EOF
# Container logs rotate at 3 x 10 MB each, on a 25 GB disk.
install -d -m 755 /etc/docker
cat >/etc/docker/daemon.json <<'EOF'
{
  "log-driver": "json-file",
  "log-opts": { "max-size": "10m", "max-file": "3" }
}
EOF
apt-get update -q
"${APT_INSTALL[@]}" docker-ce docker-ce-cli containerd.io docker-compose-plugin
if in_container; then
  skip "enabling docker.service"
else
  systemctl enable --now docker.service
fi

log "Deploy user $DEPLOY_USER"
if ! id "$DEPLOY_USER" >/dev/null 2>&1; then
  useradd --create-home --shell /bin/bash "$DEPLOY_USER"
fi
usermod -aG docker "$DEPLOY_USER"
home=$(getent passwd "$DEPLOY_USER" | cut -d: -f6)
if [[ -s /root/.ssh/authorized_keys && ! -s $home/.ssh/authorized_keys ]]; then
  install -d -m 700 -o "$DEPLOY_USER" -g "$DEPLOY_USER" "$home/.ssh"
  install -m 600 -o "$DEPLOY_USER" -g "$DEPLOY_USER" /root/.ssh/authorized_keys "$home/.ssh/authorized_keys"
fi
# Its deploy timers are systemd user units, which run only while it has a
# session unless it lingers.
if in_container; then
  skip "loginctl enable-linger $DEPLOY_USER"
else
  loginctl enable-linger "$DEPLOY_USER"
fi
if [[ ! -d $home/madgrades/.git ]]; then
  runuser -u "$DEPLOY_USER" -- git clone --quiet "$REPO_URL" "$home/madgrades"
fi

log "Swap: $SWAP_SIZE at $SWAP_FILE, swappiness 10"
# Unpacking and redacting a new course-db release is api-v2's peak, and
# 1 GB of RAM has no slack for it.
if [[ ! -f $SWAP_FILE ]]; then
  fallocate -l "$SWAP_SIZE" "$SWAP_FILE"
  chmod 600 "$SWAP_FILE"
  mkswap "$SWAP_FILE" >/dev/null
fi
grep -q "^$SWAP_FILE " /etc/fstab || echo "$SWAP_FILE none swap sw 0 0" >>/etc/fstab
echo 'vm.swappiness=10' >/etc/sysctl.d/90-madgrades.conf
if in_container; then
  skip "swapon and sysctl"
else
  swapon --show=NAME --noheadings | grep -qx "$SWAP_FILE" || swapon "$SWAP_FILE"
  sysctl -q --load /etc/sysctl.d/90-madgrades.conf
fi

log "Unattended security upgrades"
# Debian's default origins are the security archive and point releases.
cat >/etc/apt/apt.conf.d/20auto-upgrades <<'EOF'
APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";
APT::Periodic::AutocleanInterval "7";
EOF

log "Timezone UTC, journal capped"
if in_container; then
  ln -sf /usr/share/zoneinfo/UTC /etc/localtime
else
  timedatectl set-timezone UTC
fi
install -d -m 755 /etc/systemd/journald.conf.d /var/log/journal
cat >/etc/systemd/journald.conf.d/90-madgrades.conf <<'EOF'
[Journal]
Storage=persistent
SystemMaxUse=200M
SystemMaxFileSize=20M
RuntimeMaxUse=32M
MaxRetentionSec=1month
EOF
if in_container; then
  skip "restarting systemd-journald"
else
  systemctl restart systemd-journald
fi

if [[ ${DISABLE_CLOUD_INIT:-} == 1 ]]; then
  log "cloud-init off at the next boot"
  install -d /etc/cloud
  touch /etc/cloud/cloud-init.disabled
fi

log "Firewall: only Cloudflare reaches 80 and 443"
install -d -m 755 /etc/madgrades/cloudflare
for v in 4 6; do
  ranges=$(curl -fsS "https://www.cloudflare.com/ips-v$v")
  # A truncated or odd answer would lock Cloudflare out; keep the old file.
  if ! grep -qE '^[0-9a-f.:]+/[0-9]+$' <<<"$ranges" || grep -qvE '^[0-9a-f.:]+/[0-9]+$' <<<"$ranges"; then
    echo "Cloudflare's ips-v$v doesn't look like a list of ranges" >&2
    exit 1
  fi
  printf '%s\n' "$ranges" >"/etc/madgrades/cloudflare/ips-v$v"
done
install -m 755 "$home/madgrades/deploy/firewall.sh" /usr/local/sbin/madgrades-firewall
install -m 644 "$home/madgrades/deploy/madgrades-firewall.service" /etc/systemd/system/
if in_container; then
  skip "applying the firewall rules"
else
  systemctl daemon-reload
  systemctl enable madgrades-firewall.service
  systemctl restart madgrades-firewall.service
fi

log "TCP: larger initial window"
install -m 755 "$home/madgrades/deploy/initcwnd.sh" /usr/local/sbin/madgrades-initcwnd
install -m 644 "$home/madgrades/deploy/madgrades-initcwnd.service" "$home/madgrades/deploy/madgrades-initcwnd.timer" /etc/systemd/system/
if in_container; then
  skip "changing the default route"
else
  systemctl daemon-reload
  systemctl enable --now madgrades-initcwnd.timer
  systemctl start madgrades-initcwnd.service
fi

log "SSH: keys only"
if [[ ! -s /root/.ssh/authorized_keys && ! -s $home/.ssh/authorized_keys ]]; then
  echo "No SSH key in root's or $DEPLOY_USER's authorized_keys; leaving password logins on" >&2
  exit 1
fi
install -d -m 755 /etc/ssh/sshd_config.d
cat >/etc/ssh/sshd_config.d/10-madgrades.conf <<'EOF'
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin prohibit-password
EOF
if command -v sshd >/dev/null; then
  # sshd -t wants this, which only exists while ssh.service runs.
  install -d -m 755 /run/sshd
  sshd -t
fi
if in_container; then
  skip "reloading ssh"
else
  # Not running means socket activation, which reads the config per
  # connection.
  systemctl try-reload-or-restart ssh.service
fi

log "Done. Next: host/README.md, as $DEPLOY_USER"
