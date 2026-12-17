#!/usr/bin/env bash
# hyperforge-bootstrap — zero-to-cloned in one invocation.
#
# Usage:
#   scripts/bootstrap.sh <org> [repo]
#
# Args:
#   org    GitHub org/user to pull from (required)
#   repo   Single repo name; omit to clone the entire org
#
# Env overrides:
#   HYPERFORGE_WORKSPACE   Target dir (default: ~/dev/controlflow/<org>)
#   HYPERFORGE_SRC         Hyperforge checkout (defaults to this script's repo)
#   HYPERFORGE_TRANSPORT   ssh|https (default: https)
#   HYPERFORGE_LAYERS_REGISTRY  LSHIP-9 offline/registry directory
#   AXON_BIN              Axon executable (defaults to axon on PATH)
#   HYPERFORGE_PORT       Loopback port (default: 44104)
#
# Side effects:
#   - sudo pacman -S ... (prompts for password)
#   - Runs `gh auth login -w` if not authenticated (opens browser, prints code)
#   - Starts hyperforge server in background (port 44104) if not running
#   - Writes GitHub token into the secret store
#   - Configures gh as git credential helper (via `gh auth setup-git`)

set -euo pipefail

ORG="${1:?Usage: $0 <org> [repo]}"
REPO="${2:-}"

WORKSPACE="${HYPERFORGE_WORKSPACE:-$HOME/dev/controlflow/$ORG}"
checkout=$(cd "$(dirname "$0")/.." && pwd)
if [[ ! -f "$checkout/src/bin/hyperforge.rs" ]]; then
  checkout="$HOME/dev/controlflow/hypermemetic/hyperforge"
fi
HYPERFORGE_SRC="${HYPERFORGE_SRC:-$checkout}"
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
if [[ "$TARGET_DIR" != /* ]]; then TARGET_DIR="$HYPERFORGE_SRC/$TARGET_DIR"; fi
HYPERFORGE_BIN="$TARGET_DIR/release/hyperforge"
TRANSPORT="${HYPERFORGE_TRANSPORT:-https}"
SERVICE_PORT="${HYPERFORGE_PORT:-44104}"

log()  { printf '\033[1;36m[bootstrap]\033[0m %s\n' "$*" >&2; }
warn() { printf '\033[1;33m[bootstrap]\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31m[bootstrap] error:\033[0m %s\n' "$*" >&2; exit 1; }

export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
AXON_BIN="${AXON_BIN:-axon}"
if ! command -v "$AXON_BIN" >/dev/null; then
  die "Set AXON_BIN to the Axon executable from the LSHIP-9 offline kit"
fi

hyperforge_call() {
  "$AXON_BIN" -j -P "$SERVICE_PORT" hyperforge "$@"
}

hyperforge_ready() {
  timeout 3 "$AXON_BIN" -j -P "$SERVICE_PORT" hyperforge status >/dev/null 2>&1
}

# --- 1. System deps via pacman ------------------------------------------------
need=()
command -v git      >/dev/null || need+=(git)
command -v gh       >/dev/null || need+=(github-cli)
command -v cargo    >/dev/null || need+=(rust)
command -v python3  >/dev/null || need+=(python)
command -v wl-copy  >/dev/null || true  # optional

if ((${#need[@]})); then
  log "Installing pacman packages: ${need[*]} (sudo required)"
  sudo pacman -S --needed --noconfirm "${need[@]}"
fi

# --- 2. Hyperforge source + build ---------------------------------------------
if [[ ! -x "$HYPERFORGE_BIN" ]]; then
  if [[ ! -e "$HYPERFORGE_SRC/.git" ]]; then
    log "Cloning hyperforge into $HYPERFORGE_SRC"
    mkdir -p "$(dirname "$HYPERFORGE_SRC")"
    git clone https://github.com/hypermemetic/hyperforge.git "$HYPERFORGE_SRC"
  fi
  log "Building hyperforge (release, ~3 min)"
  if [[ -f "$HYPERFORGE_SRC/scripts/prepare-layers.py" ]]; then
    python3 "$HYPERFORGE_SRC/scripts/prepare-layers.py"
  fi
  (cd "$HYPERFORGE_SRC" && cargo build --locked --release --bin hyperforge)
fi

# --- 3. GitHub auth ------------------------------------------------------------
if ! gh auth status -h github.com >/dev/null 2>&1; then
  warn "GitHub auth required. Browser will open; paste the code when prompted."
  warn "If the code shows, it's also copied to your clipboard (wl-copy)."
  # Start gh auth login in background so we can scrape the code for wl-copy.
  tmp=$(mktemp)
  ( gh auth login -h github.com -w -p https 2>&1 | tee "$tmp" ) &
  ghpid=$!
  # Wait up to 10s for the code line to appear, then copy to clipboard.
  for _ in $(seq 1 20); do
    code=$(grep -oE '[A-Z0-9]{4}-[A-Z0-9]{4}' "$tmp" 2>/dev/null | head -1 || true)
    [[ -n "$code" ]] && break
    sleep 0.5
  done
  if [[ -n "${code:-}" ]] && command -v wl-copy >/dev/null; then
    printf '%s' "$code" | wl-copy
    log "One-time code $code copied to clipboard."
  fi
  wait $ghpid
  rm -f "$tmp"
fi

log "Configuring git to use gh as HTTPS credential helper"
gh auth setup-git

# --- 4. Start Hyperforge and wait for an actual Layers answer ------------------
if ! hyperforge_ready; then
  log "Starting hyperforge (transport=$TRANSPORT) on port $SERVICE_PORT"
  mkdir -p "$HOME/.cache"
  HYPERFORGE_TRANSPORT="$TRANSPORT" \
    nohup "$HYPERFORGE_BIN" --port "$SERVICE_PORT" >"$HOME/.cache/hyperforge.log" 2>&1 &
  daemon=$!
  deadline=$((SECONDS + 30))
  until hyperforge_ready; do
    kill -0 "$daemon" 2>/dev/null || die "Hyperforge exited. See $HOME/.cache/hyperforge.log"
    if ((SECONDS >= deadline)); then
      kill "$daemon" 2>/dev/null || true
      die "Hyperforge did not answer Axon on port $SERVICE_PORT"
    fi
    sleep 1
  done
  disown "$daemon"
fi

# --- 5. Ask Hyperforge to read the token from gh and import the org -------------
log "Importing org '$ORG' from GitHub"
hyperforge_call orgs bootstrap --name "$ORG" --provider github \
  --token gh-token:// --import-repos true >/dev/null

# --- 6. Clone ------------------------------------------------------------------
mkdir -p "$WORKSPACE"
if [[ -n "$REPO" ]]; then
  log "Cloning single repo $ORG/$REPO into $WORKSPACE/$REPO"
  hyperforge_call repos clone --org "$ORG" --name "$REPO" --dest "$WORKSPACE/$REPO"
else
  log "Cloning entire org $ORG into $WORKSPACE"
  hyperforge_call workspaces from_org --org "$ORG" --target-path "$WORKSPACE" --clone true
fi

log "Done. Workspace: $WORKSPACE"
