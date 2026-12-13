#!/usr/bin/env bash
set -euo pipefail

PORT="${CHEESLY_PORT:-8991}"
DEPLOY_PATH="${CHEESLY_DEPLOY_PATH:-/opt/cheesly}"

# Strip potential Windows CRLF from uploaded files defensively
sed -i 's/\r$//' /tmp/cheesly-server.service /tmp/cheesly.logrotate /tmp/cheesly-server.env

echo "=== [1/7] Creating isolated cheesly service account & directories ==="
if ! id -u cheesly >/dev/null 2>&1; then
  sudo useradd --system --home-dir "${DEPLOY_PATH}" --shell /usr/sbin/nologin cheesly
fi

sudo mkdir -p \
  "${DEPLOY_PATH}/server" \
  "${DEPLOY_PATH}/bin" \
  /var/lib/cheesly/releases \
  /var/lib/cheesly/manifests \
  /var/log/cheesly \
  /etc/cheesly

echo "=== [2/7] Removing legacy Stockfish directory (Cheesly Engine is sole remote engine) ==="
sudo rm -rf "${DEPLOY_PATH}/stockfish"

echo "=== [3/7] Provisioning isolated PostgreSQL role & database ==="
DB_URL="$(grep '^DATABASE_URL=' /tmp/cheesly-server.env | cut -d'=' -f2-)"
DB_PASS="$(python3 -c 'import urllib.parse, sys; u = urllib.parse.urlparse(sys.argv[1]); print(u.password or "")' "${DB_URL}")"
DB_USER="$(python3 -c 'import urllib.parse, sys; u = urllib.parse.urlparse(sys.argv[1]); print(u.username or "cheesly")' "${DB_URL}")"
DB_NAME="$(python3 -c 'import urllib.parse, sys; u = urllib.parse.urlparse(sys.argv[1]); print((u.path or "/cheesly").lstrip("/"))' "${DB_URL}")"

sudo -u postgres psql -v ON_ERROR_STOP=1 <<SQL
DO \$\$
BEGIN
  IF NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = '${DB_USER}') THEN
    EXECUTE format('CREATE ROLE %I WITH LOGIN PASSWORD %L', '${DB_USER}', '${DB_PASS}');
  ELSE
    EXECUTE format('ALTER ROLE %I WITH PASSWORD %L', '${DB_USER}', '${DB_PASS}');
  END IF;
END
\$\$;
SQL

if ! sudo -u postgres psql -tAc "SELECT 1 FROM pg_database WHERE datname='${DB_NAME}'" | grep -q 1; then
  sudo -u postgres createdb -O "${DB_USER}" "${DB_NAME}"
fi
sudo -u postgres psql -d "${DB_NAME}" -c "GRANT ALL PRIVILEGES ON DATABASE \"${DB_NAME}\" TO \"${DB_USER}\"; GRANT ALL ON SCHEMA public TO \"${DB_USER}\";"

echo "=== [4/7] Extracting source & building cheesly-server + cheesly-uci (release) ==="
BUILD_DIR="/tmp/cheesly-build-src"
rm -rf "${BUILD_DIR}"
mkdir -p "${BUILD_DIR}"
tar -xzf /tmp/cheesly-server-src.tar.gz -C "${BUILD_DIR}"

export PATH="${HOME}/.cargo/bin:${PATH}"
if ! command -v cargo >/dev/null 2>&1; then
  echo "Rust toolchain missing; installing rustup for build user..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
  export PATH="${HOME}/.cargo/bin:${PATH}"
fi

cd "${BUILD_DIR}"
export CARGO_TARGET_DIR="/tmp/cheesly-cargo-target"
cargo build --release -p cheesly-server
# Compile remote cheesly-uci with native CPU ISA (BMI2 PEXT, POPCNT, TZCNT, AVX2 on Zen 5!)
RUSTFLAGS="-C target-cpu=native" cargo build --release -p cheesly-chess-engine --bin cheesly-uci

echo "=== [5/7] Installing cheesly-server + remote cheesly-uci engine & isolated config ==="
if [ -f "${DEPLOY_PATH}/bin/cheesly-server" ]; then
  sudo cp -f "${DEPLOY_PATH}/bin/cheesly-server" "${DEPLOY_PATH}/bin/cheesly-server.prev"
fi
sudo install -m 0755 "${CARGO_TARGET_DIR}/release/cheesly-server" "${DEPLOY_PATH}/bin/cheesly-server.new"
sudo mv -f "${DEPLOY_PATH}/bin/cheesly-server.new" "${DEPLOY_PATH}/bin/cheesly-server"

if [ -f "${DEPLOY_PATH}/bin/cheesly-uci" ]; then
  sudo cp -f "${DEPLOY_PATH}/bin/cheesly-uci" "${DEPLOY_PATH}/bin/cheesly-uci.prev"
fi
sudo install -m 0755 "${CARGO_TARGET_DIR}/release/cheesly-uci" "${DEPLOY_PATH}/bin/cheesly-uci.new"
sudo mv -f "${DEPLOY_PATH}/bin/cheesly-uci.new" "${DEPLOY_PATH}/bin/cheesly-uci"

sudo install -m 0600 -o cheesly -g cheesly /tmp/cheesly-server.env /etc/cheesly/server.env
rm -f /tmp/cheesly-server.env

sudo chown -R cheesly:cheesly "${DEPLOY_PATH}" /var/lib/cheesly /var/log/cheesly
sudo chmod 0755 "${DEPLOY_PATH}" "${DEPLOY_PATH}/bin" "${DEPLOY_PATH}/server"

echo "=== [6/7] Installing systemd unit, logrotate & Cloudflare UFW rules for port ${PORT} ==="
sudo install -m 0644 /tmp/cheesly-server.service /etc/systemd/system/cheesly-server.service
sudo install -m 0644 /tmp/cheesly.logrotate /etc/logrotate.d/cheesly

if command -v ufw >/dev/null 2>&1 && sudo ufw status | grep -q "Status: active"; then
  CF_V4="$(curl -fsSL https://www.cloudflare.com/ips-v4 || true)"
  CF_V6="$(curl -fsSL https://www.cloudflare.com/ips-v6 || true)"
  for cidr in ${CF_V4} ${CF_V6}; do
    sudo ufw allow proto tcp from "${cidr}" to any port "${PORT}" comment "Cloudflare to cheesly" >/dev/null || true
  done
fi

sudo systemctl daemon-reload
sudo systemctl enable cheesly-server
sudo systemctl restart cheesly-server

echo "=== [7/7] Verifying cheesly-server health ==="
for i in $(seq 1 15); do
  if curl -fsS "http://127.0.0.1:${PORT}/api/v1/health"; then
    echo ""
    echo "cheesly-server (remote Cheesly Engine) is UP and healthy on port ${PORT}!"
    exit 0
  fi
  sleep 1
done

echo "ERROR: cheesly-server failed health check! Recent logs:"
sudo journalctl -u cheesly-server -n 40 --no-pager
exit 1
