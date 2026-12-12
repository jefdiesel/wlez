#!/usr/bin/env bash
# Deploy wLEZ to the LEZ v0.4.1 testnet and run the write-once CreateToken initialization.
# Modelled on reference/vest/deploy/deploy.sh.
#
# Dry run by default: pass --send to broadcast.
#
# Usage:
#   IMMUTABLE=1 TOKEN_NAME=wLEZ \
#   PAYER=<base58-payer-id> \
#   WLEZ_CLI=<path/to/wlez> \
#   WLEZ_ELF=<path/to/wlez_guest.bin> \
#   LEE_WALLET_HOME_DIR=<deployer-wallet-dir> \
#     bash deploy/deploy-testnet.sh [--send] [--profile FILE] [--state FILE] [STEP ...]
#
# Fixed-forever settings (NO defaults — the script refuses to run without both):
#   IMMUTABLE=0|1      1 passes --immutable to program-loader deploy (permanent, non-upgradable);
#                      0 deploys updatable (header key can program-loader update).
#   TOKEN_NAME=...     Permanent wLEZ token name (1..=64 UTF-8 bytes, e.g. wLEZ). Cannot be renamed.
#
# Required env vars:
#   IMMUTABLE                  0 or 1 (no default)
#   TOKEN_NAME                 1..=64 UTF-8 bytes (no default)
#   PAYER                      Funded deployer wallet payer account ID (base58, no Private/ prefix)
#   WLEZ_CLI                   Built `wlez` CLI binary (cargo build --release -p wlez-cli)
#   WLEZ_ELF                   Compiled wlez_guest.bin ELF
#   LEE_WALLET_HOME_DIR        Deployer wallet directory (holds storage.json & wallet_config.json)
#
# Optional env vars:
#   LEE_WALLET_PASSWORD_FILE   Mode-600/400 file containing the wallet password (read into env, never printed)
#   LEE_WALLET_PASSWORD        Wallet password (never printed)
#   EXPECTED_IMAGE_IDS         Path to expected-image-ids.txt (default: deploy/expected-image-ids.txt)
#   HEADER_FUND_AMOUNT         Native LEZ sent to the program header to pay CreateToken fee (default: 1000000)
#   PY                         Python 3 interpreter (default: python3)
#
# Steps (default: all, in order):
#   accounts deploy-wlez create-token verify
set -euo pipefail
umask 077

HERE=$(cd "$(dirname "$0")" && pwd)
REPO_ROOT=$(cd "$HERE/.." && pwd)
PY=${PY:-python3}
LIB="$PY $HERE/lib.py"

PROFILE="$REPO_ROOT/networks/lez-testnet.json"
EXPECTED_IMAGE_IDS=${EXPECTED_IMAGE_IDS:-"$HERE/expected-image-ids.txt"}
STATE_FILE="$HERE/state/testnet-deploy.env"
HEADER_FUND_AMOUNT=${HEADER_FUND_AMOUNT:-1000000}
SEND=0
STEPS=()

while [ $# -gt 0 ]; do
  case $1 in
    --send) SEND=1; shift ;;
    --profile) PROFILE=$2; shift 2 ;;
    --state) STATE_FILE=$2; shift 2 ;;
    -h|--help) sed -n '2,37p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    accounts|deploy-wlez|create-token|verify) STEPS+=("$1"); shift ;;
    *) echo "unknown argument: $1 (see --help)" >&2; exit 2 ;;
  esac
done
[ ${#STEPS[@]} -gt 0 ] || STEPS=(accounts deploy-wlez create-token verify)

say()  { printf '\n== %s\n' "$*"; }
info() { printf '   %s\n' "$*"; }
die()  { printf 'STOP: %s\n' "$*" >&2; exit 1; }
id_of() { grep -oE "Public/[1-9A-HJ-NP-Za-km-z]{32,44}" | head -1 | cut -d/ -f2; }

# ---- 1. Enforce mandatory fixed-forever parameters (NO defaults) --------------------------
if [ -z "${IMMUTABLE+x}" ] || [ -z "$IMMUTABLE" ]; then
  die "IMMUTABLE is required and has no default. Set IMMUTABLE=1 (permanent/immutable) or IMMUTABLE=0 (updatable)."
fi
case "$IMMUTABLE" in
  0|1) ;;
  *) die "IMMUTABLE must be 0 or 1 (got '$IMMUTABLE')." ;;
esac

if [ -z "${TOKEN_NAME+x}" ] || [ -z "$TOKEN_NAME" ]; then
  die "TOKEN_NAME is required and has no default (e.g. TOKEN_NAME=wLEZ). This is fixed forever on-chain."
fi
NAME_BYTES=$(printf '%s' "$TOKEN_NAME" | wc -c | tr -d ' ')
if [ "$NAME_BYTES" -lt 1 ] || [ "$NAME_BYTES" -gt 64 ]; then
  die "TOKEN_NAME must be 1..=64 UTF-8 bytes (got $NAME_BYTES bytes)."
fi

# ---- 2. Validate required inputs and password file ----------------------------------------
[ -f "$PROFILE" ] || die "network profile not found: $PROFILE"
[ -n "${PAYER:-}" ] || die "PAYER is required (base58 account id in deployer wallet)"
PAYER=${PAYER#Public/}
[ -n "${WLEZ_CLI:-}" ] || die "WLEZ_CLI is required (path to built wlez binary)"
[ -x "$WLEZ_CLI" ] || die "WLEZ_CLI is not executable: $WLEZ_CLI"
[ -n "${WLEZ_ELF:-}" ] || die "WLEZ_ELF is required (path to wlez_guest.bin)"
[ -f "$WLEZ_ELF" ] || die "WLEZ_ELF not found: $WLEZ_ELF"
[ -n "${LEE_WALLET_HOME_DIR:-}" ] || die "LEE_WALLET_HOME_DIR is required (deployer wallet folder)"
[ -d "$LEE_WALLET_HOME_DIR" ] || die "LEE_WALLET_HOME_DIR is not a directory: $LEE_WALLET_HOME_DIR"

if [ -n "${LEE_WALLET_PASSWORD_FILE:-}" ]; then
  [ -f "$LEE_WALLET_PASSWORD_FILE" ] || die "no password file at LEE_WALLET_PASSWORD_FILE"
  PERM=$(stat -f %Lp "$LEE_WALLET_PASSWORD_FILE" 2>/dev/null || stat -c %a "$LEE_WALLET_PASSWORD_FILE")
  case "$PERM" in
    600|400) ;;
    *) die "LEE_WALLET_PASSWORD_FILE must be mode 600 or 400 (got $PERM)" ;;
  esac
  LEE_WALLET_PASSWORD=$(cat "$LEE_WALLET_PASSWORD_FILE")
  export LEE_WALLET_PASSWORD
fi

# ---- 3. Load network profile (program IDs come strictly from the profile, never hard-coded)
P=$($LIB profile-read "$PROFILE") || { echo "$P"; die "profile check failed ($PROFILE)"; }
pf() { echo "$P" | $PY -c "import json,sys; d=json.load(sys.stdin); v=$1; print('' if v is None else v)"; }

NET=$(pf 'd.get("name","lez-testnet")')
RPC=$(pf 'd.get("rpc","")')
CHANNEL=$(pf 'd.get("channel_id","")')
ZONE_PIN=$(pf 'd.get("zone_id","")')
LEZ_VERSION=$(pf 'd.get("lez_version","0.4.1")')
TOKEN_PROGRAM=$(pf 'd.get("programs",{}).get("token","")')

[ -n "$RPC" ] || die "profile $PROFILE has empty rpc"
[ -n "$TOKEN_PROGRAM" ] || die "profile $PROFILE has empty programs.token"

LOOPBACK=0
case "$RPC" in
  http://127.0.0.1:*|http://localhost:*|http://\[::1\]:*) LOOPBACK=1 ;;
esac
if [ "$SEND" = 1 ] && [ "$LOOPBACK" = 0 ] && [ -z "$CHANNEL" ]; then
  die "profile $PROFILE has empty channel_id: pin it before broadcasting to a public network"
fi
if [ "$SEND" = 1 ] && [ "$LOOPBACK" = 0 ] && [ -z "$ZONE_PIN" ]; then
  die "profile $PROFILE has empty zone_id: pin it before broadcasting to a public network"
fi

# ---- 4. Resumable state file (public IDs only, never keys or passwords) -------------------
mkdir -p "$(dirname "$STATE_FILE")"
touch "$STATE_FILE"
chmod 600 "$STATE_FILE"
# shellcheck source=/dev/null
. "$STATE_FILE"
save() {
  grep -v "^$1=" "$STATE_FILE" > "$STATE_FILE.new" 2>/dev/null || true
  echo "$1=$2" >> "$STATE_FILE.new"
  mv "$STATE_FILE.new" "$STATE_FILE"
  printf -v "$1" '%s' "$2"
}
WORK=$(dirname "$STATE_FILE")

WLEZ() {
  "$WLEZ_CLI" --network "$PROFILE" --rpc "$RPC" --wallet-home "$LEE_WALLET_HOME_DIR" \
    ${ZONE:+--zone-id "$ZONE"} "$@"
}
run_tx() {
  info "\$ wlez $*"
  [ "$SEND" = 1 ] || return 0
  WLEZ "$@" 2>&1 | grep -vE '^(Stored|Transaction data)' | cut -c1-240
  return "${PIPESTATUS[0]}"
}

# ---- 5. Preflight: network check & guest image gate ---------------------------------------
say "preflight: $NET at $RPC ($([ "$SEND" = 1 ] && echo 'BROADCAST MODE (--send)' || echo 'DRY RUN: nothing is sent'))"

NC=$($LIB network-check "$RPC" "$CHANNEL" "$ZONE_PIN" "$LEZ_VERSION") || {
  echo "$NC" | $PY -c 'import json,sys; [print("   network:", e) for e in json.load(sys.stdin)["errors"]]' 2>/dev/null || echo "$NC"
  die "the chain at $RPC does not match $PROFILE"
}
nc() { echo "$NC" | $PY -c "import json,sys; print(json.load(sys.stdin)['$1'])"; }
ZONE=$(nc zone_id)
CHAIN_CHANNEL=$(nc channel_id)
CHAIN_VERSION=$(nc lez_version)
BUILD_VERSION=$($PY -c 'import json,sys; print(json.load(open(sys.argv[1]))["build"])' "$REPO_ROOT/networks/lez-versions.json")
HEIGHT=$(curl -sf -m 15 -X POST "$RPC" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"getLastBlockId","params":[]}' \
  | $PY -c 'import json,sys; print(json.load(sys.stdin)["result"])')
info "LEZ $CHAIN_VERSION, channel $CHAIN_CHANNEL, zone $ZONE, height $HEIGHT"
[ "$CHAIN_VERSION" = "$BUILD_VERSION" ] || die "chain runs LEZ $CHAIN_VERSION; this build targets $BUILD_VERSION"

IMG_LINE=$("$WLEZ_CLI" image-id "$WLEZ_ELF") || die "failed to compute image-id for $WLEZ_ELF"
read -r WLEZ_IMAGE WLEZ_SEGS _ <<< "$IMG_LINE"
[ -n "${WLEZ_IMAGE:-}" ] && [ -n "${WLEZ_SEGS:-}" ] || die "unexpected image-id output: $IMG_LINE"
WLEZ_SHA256=$($PY -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$WLEZ_ELF")
info "wlez guest ELF: $WLEZ_ELF"
info "  image_id: $WLEZ_IMAGE"
info "  segments: $WLEZ_SEGS (96 KiB each)"
info "  sha256:   $WLEZ_SHA256"

if [ -f "$EXPECTED_IMAGE_IDS" ]; then
  if GATE=$($LIB check-images "$EXPECTED_IMAGE_IDS" "$WLEZ_ELF" "$WLEZ_IMAGE"); then
    info "image gate: PASS ($EXPECTED_IMAGE_IDS)"
  else
    echo "$GATE" | $PY -c 'import json,sys; [print("   image gate:", e) for e in json.load(sys.stdin)["errors"]]' 2>/dev/null || echo "$GATE"
    [ "$SEND" = 1 ] && die "wLEZ ELF does not match $EXPECTED_IMAGE_IDS: refusing to broadcast"
    info "WARNING: wLEZ ELF does not match $EXPECTED_IMAGE_IDS (--send will refuse)"
  fi
else
  [ "$SEND" = 1 ] && die "missing $EXPECTED_IMAGE_IDS: pin the reproducible build's image ID first"
  info "WARNING: missing $EXPECTED_IMAGE_IDS (--send will refuse)"
fi

# ---- 6. Print back fixed-forever settings & require typed 'yes' before broadcasting -------
say "fixed-forever deployment parameters (review carefully)"
info "network:        $NET ($RPC)"
info "channel_id:     $CHAIN_CHANNEL"
info "zone_id:        $ZONE"
info "token_program:  $TOKEN_PROGRAM (from $PROFILE)"
info "wlez_image_id:  $WLEZ_IMAGE"
info "IMMUTABLE:      $IMMUTABLE ($([ "$IMMUTABLE" = 1 ] && echo 'IMMUTABLE FOREVER (--immutable)' || echo 'UPDATABLE (header key can upgrade)'))"
info "TOKEN_NAME:     $TOKEN_NAME (FIXED FOREVER, cannot be renamed)"
info "payer:          Public/$PAYER"
info "state_file:     $STATE_FILE"

if [ "$SEND" = 1 ]; then
  echo
  printf "Type 'yes' to broadcast to %s with IMMUTABLE=%s and TOKEN_NAME=%s: " "$NET" "$IMMUTABLE" "$TOKEN_NAME"
  read -r CONFIRM
  [ "$CONFIRM" = "yes" ] || die "aborted (you did not type 'yes'; nothing sent)"
else
  info "(dry run: pass --send to broadcast after confirming)"
fi

# ---- 7. Deployment steps ------------------------------------------------------------------
new_public_account() {
  local var=$1 id
  [ -n "${!var:-}" ] && return 0
  if [ "$SEND" = 0 ]; then
    info "would create public account for $var"
    return 0
  fi
  id=$(WLEZ wallet account new public 2>&1 | id_of)
  [ -n "$id" ] || die "failed to create public account $var"
  save "$var" "$id"
  info "$var = Public/$id"
}

step_accounts() {
  say "1. accounts in deployer wallet (saved in $STATE_FILE)"
  local i
  new_public_account WLEZ_HEADER
  for i in $(seq 1 "$WLEZ_SEGS"); do
    new_public_account "WLEZ_SEG$i"
  done
  info "wLEZ program ID (= header account): Public/${WLEZ_HEADER:-<new>} ($WLEZ_SEGS segments)"
}

step_deploy_wlez() {
  say "2. deploy wLEZ guest program"
  local header=${WLEZ_HEADER:-<wlez-header>} have="" have_img="" have_imm="" segs=() i v
  if [ -n "${WLEZ_HEADER:-}" ]; then
    have=$($LIB header-info "$RPC" "$WLEZ_HEADER" 2>/dev/null || true)
  fi
  if [ -n "$have" ]; then
    have_img=$(echo "$have" | $PY -c 'import json,sys; print(json.load(sys.stdin)["image_id"])')
    have_imm=$(echo "$have" | $PY -c 'import json,sys; print(1 if json.load(sys.stdin)["immutable"] else 0)')
    [ "$have_img" = "$WLEZ_IMAGE" ] || die "header Public/$WLEZ_HEADER holds image $have_img, not $WLEZ_IMAGE"
    [ "$have_imm" = "$IMMUTABLE" ] || die "header Public/$WLEZ_HEADER has immutable=$have_imm, expected IMMUTABLE=$IMMUTABLE"
    info "wLEZ already deployed at Public/$WLEZ_HEADER (image $have_img, immutable=$have_imm)"
    return 0
  fi

  if [ "$SEND" = 1 ]; then
    [ -n "${WLEZ_HEADER:-}" ] || die "WLEZ_HEADER is not set in $STATE_FILE (run accounts step first)"
  fi
  for i in $(seq 1 "$WLEZ_SEGS"); do
    v="WLEZ_SEG$i"
    if [ "$SEND" = 1 ] && [ -z "${!v:-}" ]; then
      die "$v is not set in $STATE_FILE (run accounts step first)"
    fi
    segs+=("Public/${!v:-<seg$i>}")
  done

  local deploy_args=(
    wallet program-loader deploy
    --elf "$WLEZ_ELF"
    --header "Public/$header"
    --segments "${segs[@]}"
    --payer "Public/$PAYER"
  )
  if [ "$IMMUTABLE" = 1 ]; then
    deploy_args+=(--immutable)
  fi

  run_tx "${deploy_args[@]}" || die "wLEZ program deploy failed"
  [ "$SEND" = 1 ] || return 0

  have=$($LIB header-info "$RPC" "$WLEZ_HEADER" 2>/dev/null || true)
  [ -n "$have" ] || die "header Public/$WLEZ_HEADER has no deployed program after deploy (rerun to resume)"
  have_img=$(echo "$have" | $PY -c 'import json,sys; print(json.load(sys.stdin)["image_id"])')
  have_imm=$(echo "$have" | $PY -c 'import json,sys; print(1 if json.load(sys.stdin)["immutable"] else 0)')
  [ "$have_img" = "$WLEZ_IMAGE" ] || die "deployed image $have_img != expected $WLEZ_IMAGE"
  [ "$have_imm" = "$IMMUTABLE" ] || die "deployed immutable=$have_imm != expected IMMUTABLE=$IMMUTABLE"
  info "deployed wLEZ: Public/$WLEZ_HEADER (image $have_img, immutable=$have_imm)"
}

step_create_token() {
  say "3. fund header account and run write-once CreateToken (TOKEN_NAME=$TOKEN_NAME)"
  local header=${WLEZ_HEADER:-<wlez-header>} have=""
  if [ -n "${WLEZ_HEADER:-}" ]; then
    have=$($LIB settings-info "$RPC" "$WLEZ_HEADER" 2>/dev/null || true)
  fi
  if [ -n "$have" ]; then
    local got_tp got_name
    got_tp=$(echo "$have" | $PY -c 'import json,sys; print(json.load(sys.stdin)["token_program"])')
    got_name=$(echo "$have" | $PY -c 'import json,sys; print(json.load(sys.stdin)["name"])')
    [ "$got_tp" = "$TOKEN_PROGRAM" ] || die "settings already pinned token_program=$got_tp, expected $TOKEN_PROGRAM"
    [ "$got_name" = "$TOKEN_NAME" ] || die "settings already pinned name='$got_name', expected '$TOKEN_NAME'"
    info "CreateToken already initialized (token_program=$got_tp, name=$got_name)"
    return 0
  fi

  if [ "$SEND" = 1 ]; then
    [ -n "${WLEZ_HEADER:-}" ] || die "WLEZ_HEADER is not set in $STATE_FILE (run accounts and deploy-wlez first)"
  fi

  # Fund the wLEZ header account so it can pay the CreateToken public tx fee.
  run_tx wallet auth-transfer send \
    --from "Public/$PAYER" \
    --to "Public/$header" \
    --amount "$HEADER_FUND_AMOUNT" || die "funding header account Public/$header failed"

  run_tx --program "$header" create-token \
    --token-program "$TOKEN_PROGRAM" \
    --name "$TOKEN_NAME" \
    --yes || die "CreateToken failed"

  [ "$SEND" = 1 ] || return 0

  have=$($LIB settings-info "$RPC" "$WLEZ_HEADER" 2>/dev/null || true)
  [ -n "$have" ] || die "settings PDA still uninitialized after CreateToken"
  info "initialized settings PDA: $have"
}

step_verify() {
  say "4. read-back verification"
  [ "$SEND" = 1 ] || { info "(dry run: nothing to read back)"; return 0; }
  [ -n "${WLEZ_HEADER:-}" ] || die "WLEZ_HEADER is not set in $STATE_FILE"

  local have have_img have_imm
  have=$($LIB header-info "$RPC" "$WLEZ_HEADER" || true)
  [ -n "$have" ] || die "missing program header at Public/$WLEZ_HEADER"
  have_img=$(echo "$have" | $PY -c 'import json,sys; print(json.load(sys.stdin)["image_id"])')
  have_imm=$(echo "$have" | $PY -c 'import json,sys; print(1 if json.load(sys.stdin)["immutable"] else 0)')
  [ "$have_img" = "$WLEZ_IMAGE" ] || die "image mismatch: $have_img != $WLEZ_IMAGE"
  [ "$have_imm" = "$IMMUTABLE" ] || die "immutable mismatch: $have_imm != $IMMUTABLE"
  info "header Public/$WLEZ_HEADER: image=$have_img immutable=$have_imm OK"

  local status_json="$WORK/status-verify.json"
  WLEZ --program "$WLEZ_HEADER" status --json > "$status_json"
  $PY - "$status_json" "$TOKEN_PROGRAM" "$TOKEN_NAME" <<'PY'
import json, sys

d = json.load(open(sys.argv[1]))
want_tp, want_name = sys.argv[2], sys.argv[3]
assert d["initialized"] is True, f"not initialized: {d}"
assert d["token_program"] == want_tp, f"token_program {d['token_program']} != {want_tp}"
assert d["name"] == want_name, f"name {d['name']} != {want_name}"
assert d["mint_authority"] == d["definition_pda"], f"mint_authority mismatch: {d}"
assert d["vault_native_lez"] == 0, f"unexpected initial vault balance: {d}"
assert d["wlez_total_supply"] == 0, f"unexpected initial supply: {d}"
assert d["invariant_ok"] is True, f"invariant_ok false: {d}"
print(f"   status OK: definition={d['definition_pda']} vault={d['vault_pda']} settings={d['settings_pda']}")
PY

  local env_out="$WORK/deployed-ids.env"
  {
    echo "# $NET, written by deploy/deploy-testnet.sh $(date -u '+%F %T') UTC. Public IDs only."
    echo "WLEZ_PROGRAM_ID=$WLEZ_HEADER"
    echo "WLEZ_IMAGE_ID=$WLEZ_IMAGE"
    echo "WLEZ_IMMUTABLE=$IMMUTABLE"
    echo "WLEZ_TOKEN_NAME=$TOKEN_NAME"
    echo "TOKEN_PROGRAM_ID=$TOKEN_PROGRAM"
    echo "LEZ_RPC_URL=$RPC"
    echo "LEZ_CHANNEL_ID=$CHAIN_CHANNEL"
    echo "LEZ_ZONE_ID=$ZONE"
  } > "$env_out"
  chmod 644 "$env_out"
  info "wrote $env_out"

  local prof_out="$WORK/lez-testnet.json"
  $LIB write-profile "$prof_out" "$PROFILE" "$WLEZ_HEADER" >/dev/null
  chmod 644 "$prof_out"
  info "wrote $prof_out (copy to networks/lez-testnet.json to publish programs.wlez_program)"
}

for s in "${STEPS[@]}"; do
  case $s in
    accounts)     step_accounts ;;
    deploy-wlez)  step_deploy_wlez ;;
    create-token) step_create_token ;;
    verify)       step_verify ;;
  esac
done

say "done ($([ "$SEND" = 1 ] && echo 'broadcast complete' || echo 'dry run: nothing sent'))"
