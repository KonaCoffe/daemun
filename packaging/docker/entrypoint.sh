#!/bin/sh
# Prepares a fresh data folder for a container, then runs `daemun "$@"`.
#
# On the first start (no config.toml yet) the server is opened to the container's network:
# SFTP on 0.0.0.0:2222 and the web console on 0.0.0.0:8022. The console needs TLS off
# loopback, so a self-signed certificate is made unless DAEMUN_WEB_TLS_CERT and
# DAEMUN_WEB_TLS_KEY name your own. DAEMUN_WEB=0 keeps the console off.
set -eu

data="${DAEMUN_DATA_DIR:-/var/lib/daemun}"
umask 077
mkdir -p "$data"
chmod 0700 "$data" 2>/dev/null || true

if [ "${1:-run}" = "run" ] && [ ! -f "$data/config.toml" ]; then
    web_enabled=true
    [ "${DAEMUN_WEB:-1}" = "0" ] && web_enabled=false
    cert="${DAEMUN_WEB_TLS_CERT:-$data/tls/web.crt}"
    key="${DAEMUN_WEB_TLS_KEY:-$data/tls/web.key}"
    if [ "$web_enabled" = true ] && [ ! -f "$cert" ]; then
        mkdir -p "$(dirname "$cert")" "$(dirname "$key")"
        openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
            -days 3650 -subj "/CN=${DAEMUN_WEB_HOSTNAME:-daemun}" \
            -addext "subjectAltName=DNS:${DAEMUN_WEB_HOSTNAME:-daemun},DNS:localhost,IP:127.0.0.1" \
            -keyout "$key" -out "$cert" >/dev/null 2>&1
        echo "daemun: made a self-signed certificate for the web console ($cert)"
    fi
    cat > "$data/config.toml" <<TOML
[server]
listen_addr = "0.0.0.0"
port = ${DAEMUN_PORT:-2222}

[firewall]
manage = false

[web]
enabled = $web_enabled
listen = "0.0.0.0:${DAEMUN_WEB_PORT:-8022}"
tls_cert = "$cert"
tls_key = "$key"
TOML
    echo "daemun: wrote $data/config.toml"
fi

exec daemun "$@"
