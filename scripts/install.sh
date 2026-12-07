#!/usr/bin/env bash
#
# install.sh - Automated workstation installer and runner for Localbyte
#
# Usage:
#   curl -sSL http://<publisher-host>:9140/install.sh | bash
#   curl -sSL http://<publisher-host>:9140/install.sh | bash -s -- --model <model.gguf>
#
set -euo pipefail

# Visual markers
GREEN='\033[92m'
RED='\033[91m'
YELLOW='\033[93m'
CYAN='\033[96m'
BOLD='\033[1m'
RESET='\033[0m'

TICK="${GREEN}✓${RESET}"
CROSS="${RED}✗${RESET}"
INFO="${CYAN}ℹ${RESET}"
WARN="${YELLOW}⚠${RESET}"

step() {
    local title="$1"
    local detail="${2:-}"
    if [ -n "$detail" ]; then
        echo -e " ${TICK} ${BOLD}${title}${RESET}: ${detail}"
    else
        echo -e " ${TICK} ${BOLD}${title}${RESET}"
    fi
}

warn() {
    local title="$1"
    local detail="${2:-}"
    echo -e " ${WARN} ${BOLD}${title}${RESET}: ${detail}"
}

fail() {
    local title="$1"
    local reason="${2:-}"
    echo -e " ${CROSS} ${BOLD}${title}${RESET}: ${reason}" >&2
    exit 1
}

echo -e "\n${BOLD}=== Localbyte Workstation Setup & Launch ===${RESET}\n"

# 1. Platform & User Preflight
[ "$(id -u)" -ne 0 ] || fail "User Check" "Do not run as root/sudo. Run as normal user."
[ "$(uname -s):$(uname -m)" = "Linux:x86_64" ] || fail "Platform" "Linux x86_64 required (other platforms unsupported)."

for tool in curl tar gzip sha256sum python3; do
    command -v "$tool" >/dev/null 2>&1 || fail "Missing Tool" "'$tool' is required but not installed."
done
step "Platform & Prerequisites" "Linux x86_64, normal user, required tools present"

# Parse CLI arguments
ORIGIN_URL="${LOCALBYTE_ORIGIN:-}"
MODEL_OVERRIDE=""
DETACH=0
NO_START=0
ENV_PATH="${HOME}/o/env/llama-cpp"
NODE_NAME="$(hostname -s 2>/dev/null || hostname)"

while [ $# -gt 0 ]; do
    case "$1" in
        --origin) ORIGIN_URL="$2"; shift 2 ;;
        --model) MODEL_OVERRIDE="$2"; shift 2 ;;
        --env-path) ENV_PATH="$2"; shift 2 ;;
        --node-name) NODE_NAME="$2"; shift 2 ;;
        -d|--detach) DETACH=1; shift ;;
        --no-start) NO_START=1; shift ;;
        http://*|https://*) ORIGIN_URL="$1"; shift ;;
        *) warn "CLI Argument" "Unknown option: $1"; shift ;;
    esac
done

# If ORIGIN_URL is not provided, default to localhost:9140 or fallback to prompt
if [ -z "$ORIGIN_URL" ]; then
    ORIGIN_URL="http://localhost:9140"
fi
ORIGIN_URL="${ORIGIN_URL%/}"

# 2. Check or download distribution release
umask 077
DOWNLOAD_DIR="${HOME}/Downloads"
mkdir -p "${DOWNLOAD_DIR}"
ARCHIVE_PATH="${DOWNLOAD_DIR}/localbyte.tar.gz"

step "Distribution Source" "${ORIGIN_URL}"
curl --fail --location --silent --show-error --output "${ARCHIVE_PATH}" "${ORIGIN_URL}/api/v1/distribution/localbyte.tar.gz" \
    || fail "Download" "Failed to download localbyte.tar.gz from ${ORIGIN_URL}"
step "Release Archive" "Downloaded to ${ARCHIVE_PATH}"

# 3. Extract & Verify Checksums
INSTALL_DIR=$(mktemp -d "${HOME}/localbyte.XXXXXX")
tar -xzf "${ARCHIVE_PATH}" -C "${INSTALL_DIR}"
cp "${ARCHIVE_PATH}" "${INSTALL_DIR}/"
(cd "${INSTALL_DIR}" && sha256sum -c SHA256SUMS >/dev/null 2>&1) || fail "Integrity" "SHA256 checksum verification failed."
step "Integrity & Checksums" "SHA256 verified for all bundle artifacts"

# 4. Install Release Binaries (via bundle install.py)
python3 "${INSTALL_DIR}/install.py" install >/dev/null 2>&1 || true

# Locate installed release
RELEASES_DIR="${HOME}/.local/share/localbyte/releases"
DAEMON_BIN=""
RUNNER_BIN=""
if [ -d "${RELEASES_DIR}" ]; then
    for r in $(ls -td "${RELEASES_DIR}"/* 2>/dev/null); do
        if [ -x "${r}/localbyte" ] && [ -x "${r}/localbyte-runner" ]; then
            DAEMON_BIN="${r}/localbyte"
            RUNNER_BIN="${r}/localbyte-runner"
            break
        fi
    done
fi
[ -n "${DAEMON_BIN}" ] || DAEMON_BIN="${INSTALL_DIR}/localbyte"
[ -n "${RUNNER_BIN}" ] || RUNNER_BIN="${INSTALL_DIR}/localbyte-runner"
[ -x "${DAEMON_BIN}" ] && [ -x "${RUNNER_BIN}" ] || fail "Installation" "Release executables not ready."
step "Installed Release" "${DAEMON_BIN}"

# 5. Environment & Model Discovery
[ -e "${ENV_PATH}" ] || fail "Environment" "Target directory or symlink does not exist: ${ENV_PATH}"
COMPOSE_FILE="${ENV_PATH}/docker-compose.yml"
[ -f "${COMPOSE_FILE}" ] || [ -f "${ENV_PATH}/docker-compose.yaml" ] || fail "Compose" "No docker-compose.yml in ${ENV_PATH}"
[ -f "${COMPOSE_FILE}" ] || COMPOSE_FILE="${ENV_PATH}/docker-compose.yaml"
step "Docker Compose" "${COMPOSE_FILE}"

MODELS_DIR="${ENV_PATH}/models"
[ -d "${MODELS_DIR}" ] || fail "Models" "models/ directory not found in ${ENV_PATH}"

SELECTED_MODEL="${MODEL_OVERRIDE}"
if [ -z "${SELECTED_MODEL}" ]; then
    # Auto-detect first .gguf model
    for m in "${MODELS_DIR}"/*.gguf; do
        [ -e "$m" ] || continue
        m_base="$(basename "$m")"
        case "$m_base" in
            *.Identifier) continue ;;
            *) SELECTED_MODEL="$m_base"; break ;;
        esac
    done
fi
[ -n "${SELECTED_MODEL}" ] || fail "Models" "No valid .gguf model found in ${MODELS_DIR}"
step "Model Configured" "${SELECTED_MODEL}"

# 6. Network Interface Detection & Allowed Hosts
ACTIVE_IFACES=()
IPS=("127.0.0.1" "localhost")

if command -v ip >/dev/null 2>&1; then
    while IFS= read -r iface; do
        [ -n "$iface" ] && ACTIVE_IFACES+=("$iface")
    done < <(ip -o link show up | awk -F': ' '{print $2}' | grep -v -E '^(lo|loopback|docker|br-|veth)' || true)

    while IFS= read -r ip_addr; do
        [ -n "$ip_addr" ] && IPS+=("$ip_addr")
    done < <(ip -o -4 addr show scope global | awk '{print $4}' | cut -d/ -f1 || true)
fi

if [ ${#ACTIVE_IFACES[@]} -eq 0 ]; then
    ACTIVE_IFACES=("eth1")
fi
step "Network Interfaces" "${ACTIVE_IFACES[*]}"

PORT="9140"
ALLOWED_HOSTS_ENTRIES=()
for ip in "${IPS[@]}"; do
    ALLOWED_HOSTS_ENTRIES+=("\"${ip}:${PORT}\"")
done
ALLOWED_HOSTS_ENTRIES+=("\"${NODE_NAME}:${PORT}\"")
ALLOWED_HOSTS_STR=$(IFS=,; echo "${ALLOWED_HOSTS_ENTRIES[*]}")
DISC_IFACES_STR=$(printf '"%s", ' "${ACTIVE_IFACES[@]}")
DISC_IFACES_STR="${DISC_IFACES_STR%, }"

# 7. Generate ~/.config/localbyte/config.toml (mode 0600)
CONFIG_DIR="${HOME}/.config/localbyte"
mkdir -p "${CONFIG_DIR}"
CONFIG_FILE="${CONFIG_DIR}/config.toml"

cat <<EOF > "${CONFIG_FILE}"
runner_binary = "${RUNNER_BIN}"

[node]
name = "${NODE_NAME}"
listen = "0.0.0.0:${PORT}"
allowed_hosts = [${ALLOWED_HOSTS_STR}]
discovery_interfaces = [${DISC_IFACES_STR}]

[[projects]]
id = "llama-cpp"
compose_file = "${COMPOSE_FILE}"
project_name = "llama-cpp"

[[environments]]
id = "llama-inference"
project = "llama-cpp"
service = "llama-svc-spark-env"
models_host_path = "${MODELS_DIR}"
models_container_path = "/workspace/models"
model = "${SELECTED_MODEL}"
version = "context-32k-kv-q4"
health_url = "http://127.0.0.1:8080/health"
inference_port = 8080
startup_timeout_secs = 300
stop_timeout_secs = 15

[[environments.versions]]
id = "context-32k-kv-q4"
executable = "/workspace/llama.cpp/build/bin/llama-server"
working_directory = "/workspace"
args = ["--host", "0.0.0.0", "--port", "8080", "--parallel", "1", "--ctx-size", "32768", "--n-gpu-layers", "999", "--flash-attn", "on", "--cache-type-k", "q4_0", "--cache-type-v", "q4_0"]
env = { LD_LIBRARY_PATH = "/workspace/llama.cpp/build/bin" }

[[environments.versions]]
id = "context-64k-kv-q4"
executable = "/workspace/llama.cpp/build/bin/llama-server"
working_directory = "/workspace"
args = ["--host", "0.0.0.0", "--port", "8080", "--parallel", "1", "--ctx-size", "65536", "--n-gpu-layers", "999", "--flash-attn", "on", "--cache-type-k", "q4_0", "--cache-type-v", "q4_0"]
env = { LD_LIBRARY_PATH = "/workspace/llama.cpp/build/bin" }

[[environments.versions]]
id = "context-128k-kv-q4"
executable = "/workspace/llama.cpp/build/bin/llama-server"
working_directory = "/workspace"
args = ["--host", "0.0.0.0", "--port", "8080", "--parallel", "1", "--ctx-size", "131072", "--n-gpu-layers", "999", "--flash-attn", "on", "--cache-type-k", "q4_0", "--cache-type-v", "q4_0"]
env = { LD_LIBRARY_PATH = "/workspace/llama.cpp/build/bin" }
EOF
chmod 0600 "${CONFIG_FILE}"
step "Configuration Saved" "${CONFIG_FILE} (mode 0600)"

echo -e "\n${GREEN}${BOLD}Setup completed successfully!${RESET}\n"

# 8. Start Localbyte
if [ "${NO_START}" -eq 1 ]; then
    step "Localbyte Launch" "Skipped as requested (--no-start)"
    exit 0
fi

if pgrep -f "localbyte.*--config" >/dev/null 2>&1; then
    EXISTING_PIDS=$(pgrep -f "localbyte.*--config" | tr '\n' ' ')
    warn "Daemon Status" "Localbyte is already running (PID: ${EXISTING_PIDS})"
    echo -e " ${INFO} If you want to restart it: pkill -f localbyte && ${DAEMON_BIN} --config ${CONFIG_FILE}"
    exit 0
fi

if [ "${DETACH}" -eq 1 ]; then
    nohup "${DAEMON_BIN}" --config "${CONFIG_FILE}" >/dev/null 2>&1 &
    sleep 1
    PID=$!
    step "Localbyte Launch" "Daemon started in background (PID ${PID})"
else
    step "Localbyte Launch" "Starting daemon in foreground (Ctrl+C to stop)..."
    echo "------------------------------------------------------------"
    exec "${DAEMON_BIN}" --config "${CONFIG_FILE}"
fi
