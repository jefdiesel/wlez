#!/usr/bin/env bash
# End-to-end test for wrapped LEZ (wLEZ) against a fresh standalone LEZ v0.4.1 sequencer,
# using the `wlez` CLI directly (real WalletCore signing & sending, no submit-cmd hook).
# Modelled on reference/names-core/wallet-e2e.sh and reference/vest/deploy/rehearse.sh.
#
# Never hard-codes any key: the funder is LEZ's published local-test genesis account fetched
# at run time via tools/lez-test-key.sh. Never point this script at a public network.
#
# Required environment variables:
#   CHAIN_BIN or SEQ_BIN  either `wlez-local-chain` (cargo build --release -p wlez-e2e --features chain)
#                         or LEZ v0.4.1 `sequencer_service` built with `--features standalone`
#   SEQ_CONFIG            LEZ v0.4.1 lez/sequencer/service/networks/local.json (alias: LOCAL_JSON)
#   WLEZ_CLI              the `wlez` CLI (cargo build --release -p wlez-cli)
#   WLEZ_ELF              wlez_guest.bin (from cargo build -p wlez-methods)
#   TOKEN_ELF             token_guest.bin (from cargo build -p wlez-methods)
#   WORK                  a new, empty directory for chain state and throwaway wallets (or pass as $1)
#
# Optional environment variables:
#   LEZ_REPO              local checkout of logos-execution-zone at v0.4.1 (used by lez-test-key.sh)
#   RPC_PORT              loopback JSON-RPC port (default 3230)
#   METRICS_PORT          loopback metrics port (default 9230)
#   RISC0_DEV_MODE        dev-mode receipts for local chain (default 1)
set -euo pipefail
umask 077

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
SEQ_CONFIG=${SEQ_CONFIG:-${LOCAL_JSON:-}}
WORK=${WORK:-${1:-}}

if [ -z "${CHAIN_BIN:-}" ] && [ -z "${SEQ_BIN:-}" ]; then
  echo "set CHAIN_BIN (wlez-local-chain) or SEQ_BIN (sequencer_service --features standalone)" >&2
  exit 2
fi
for v in SEQ_CONFIG WLEZ_CLI WLEZ_ELF TOKEN_ELF WORK; do
  [ -n "${!v:-}" ] || { echo "set $v" >&2; exit 2; }
done
for f in "$SEQ_CONFIG" "$WLEZ_CLI" "$WLEZ_ELF" "$TOKEN_ELF"; do
  [ -f "$f" ] || { echo "no such file: $f" >&2; exit 2; }
done
[ -x "$WLEZ_CLI" ] || { echo "WLEZ_CLI is not executable: $WLEZ_CLI" >&2; exit 2; }
if [ -n "${CHAIN_BIN:-}" ]; then
  [ -x "$CHAIN_BIN" ] || { echo "CHAIN_BIN is not executable: $CHAIN_BIN" >&2; exit 2; }
else
  [ -x "$SEQ_BIN" ] || { echo "SEQ_BIN is not executable: $SEQ_BIN" >&2; exit 2; }
fi

RPC_PORT=${RPC_PORT:-3230}
METRICS_PORT=${METRICS_PORT:-9230}
RPC=http://127.0.0.1:$RPC_PORT

# Fetch LEZ's published local-test key at run time (never hard-coded).
LOCAL_TEST_KEY=$(bash "$REPO_ROOT/tools/lez-test-key.sh" PRIVATE_KEY_PUB_ACC_A)

rpc() {
  curl -sf -m 10 -X POST "$RPC" -H 'Content-Type: application/json' \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":${2:-[]}}"
}
say() { echo; echo "## $(date -u +%H:%M:%S) $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
id_of() { grep -oE "$1/[1-9A-HJ-NP-Za-km-z]{32,44}" | head -1 | cut -d/ -f2; }
ikey_of() { grep -oE 'initial key [0-9a-f]{64,66}' | head -1 | awk '{print $3}'; }

if rpc getLastBlockId >/dev/null 2>&1; then
  fail "something already answers on $RPC; this script only runs its own fresh chain"
fi
if [ -e "$WORK" ] && [ -n "$(ls -A "$WORK")" ]; then
  fail "$WORK is not empty; give a new directory"
fi
mkdir -p "$WORK"
WORK=$(cd "$WORK" && pwd)

SEQ_PID=
cleanup() {
  if [ -n "$SEQ_PID" ]; then
    kill -INT "$SEQ_PID" 2>/dev/null || kill "$SEQ_PID" 2>/dev/null || true
    wait "$SEQ_PID" 2>/dev/null || true
    echo "sequencer stopped"
  fi
}
trap cleanup EXIT

say "1. boot fresh standalone LEZ v0.4.1 sequencer on $RPC"
export RISC0_DEV_MODE=${RISC0_DEV_MODE:-1}
if [ -n "${CHAIN_BIN:-}" ]; then
  RUST_LOG=warn "$CHAIN_BIN" "$WORK" "$RPC_PORT" "$SEQ_CONFIG" >> "$WORK/sequencer.log" 2>&1 < /dev/null &
  SEQ_PID=$!
else
  "$SEQ_BIN" setup "$WORK/seq" --config "$SEQ_CONFIG" \
    --funding-public-key 0101010101010101010101010101010101010101010101010101010101010100 \
    --create-channel \
    > "$WORK/seq-setup.log" 2>&1 || { cat "$WORK/seq-setup.log"; fail "sequencer setup"; }
  RUST_LOG=warn "$SEQ_BIN" start "$WORK/seq" \
    --rpc-listen-address "127.0.0.1:$RPC_PORT" \
    --metrics-listen-address "127.0.0.1:$METRICS_PORT" \
    >> "$WORK/sequencer.log" 2>&1 < /dev/null &
  SEQ_PID=$!
fi

for _ in $(seq 1 60); do rpc getLastBlockId >/dev/null 2>&1 && break; sleep 2; done
rpc getLastBlockId >/dev/null || { tail -40 "$WORK/sequencer.log"; fail "sequencer did not answer"; }
CHANNEL=$(rpc getChannelId | python3 -c 'import json,sys; v=json.load(sys.stdin)["result"]; print(bytes(v).hex() if isinstance(v,list) else str(v).removeprefix("0x").lower())')
ZONE=$(rpc getZoneId | python3 -c 'import json,sys; v=json.load(sys.stdin)["result"]; print(bytes(v).hex() if isinstance(v,list) else str(v).removeprefix("0x").lower())')
echo "sequencer up (pid $SEQ_PID, channel $CHANNEL, zone $ZONE)"

export LEE_WALLET_PASSWORD=
DEPLOYER=$WORK/wallet-deployer
ALICE_WALLET=$WORK/wallet-alice
BOB_WALLET=$WORK/wallet-bob

W_RAW() {
  local w=$1; shift
  "$WLEZ_CLI" --rpc "$RPC" --wallet-home "$w" --zone-id "$ZONE" "$@"
}

new_public_in() {
  local w=$1 out id
  out=$(W_RAW "$w" wallet account new public 2>&1)
  id=$(printf '%s\n' "$out" | id_of Public)
  [ -n "$id" ] || { printf '%s\n' "$out" >&2; fail "failed to create public account in $w"; }
  echo "$id"
}

initial_key_in() {
  local w=$1 acct=$2 out ik
  out=$(W_RAW "$w" wallet account get --account-id "Public/$acct" --keys 2>&1)
  ik=$(printf '%s\n' "$out" | ikey_of)
  [ -n "$ik" ] || { printf '%s\n' "$out" >&2; fail "failed to read initial key for Public/$acct"; }
  echo "$ik"
}

deploy_program() {
  local elf=$1 img_line img count header segs=() i
  img_line=$("$WLEZ_CLI" image-id "$elf") || fail "image-id failed for $elf"
  read -r img count _ <<< "$img_line"
  [ -n "$img" ] && [ -n "$count" ] || fail "unexpected image-id output: $img_line"
  header=$(new_public_in "$DEPLOYER")
  for i in $(seq 1 "$count"); do
    segs+=("Public/$(new_public_in "$DEPLOYER")")
  done
  echo "deploying $(basename "$elf") (image $img, $count segments) at $header" >&2
  W_RAW "$DEPLOYER" wallet program-loader deploy \
    --elf "$elf" \
    --header "Public/$header" \
    --segments "${segs[@]}" \
    --payer "Public/$F" \
    2>&1 | grep -vE '^(Stored|Transaction data)' | cut -c1-200 >&2
  echo "$header"
}

say "2. create throwaway wallets (deployer, Alice, Bob) and fund from local-test genesis account"
F=$(W_RAW "$DEPLOYER" wallet account import public --secret "$LOCAL_TEST_KEY" 2>&1 | id_of Public)
unset LOCAL_TEST_KEY
[ -n "$F" ] || fail "import of local-test account"

ALICE=$(new_public_in "$ALICE_WALLET")
ALICE_IK=$(initial_key_in "$ALICE_WALLET" "$ALICE")
BOB=$(new_public_in "$BOB_WALLET")
BOB_IK=$(initial_key_in "$BOB_WALLET" "$BOB")
echo "F=$F  ALICE=$ALICE  BOB=$BOB"

W_RAW "$DEPLOYER" wallet auth-transfer send --from "Public/$F" --to-initial-key "$ALICE_IK" --amount 50000000 \
  2>&1 | grep -vE '^(Stored|Transaction data)' | cut -c1-200
W_RAW "$DEPLOYER" wallet auth-transfer send --from "Public/$F" --to-initial-key "$BOB_IK" --amount 50000000 \
  2>&1 | grep -vE '^(Stored|Transaction data)' | cut -c1-200

say "3. deploy token_guest and wlez_guest through wlez wallet program-loader deploy"
TOKEN_PROG=$(deploy_program "$TOKEN_ELF")
WLEZ_PROG=$(deploy_program "$WLEZ_ELF")
echo "TOKEN_PROG=$TOKEN_PROG  WLEZ_PROG=$WLEZ_PROG"

# Fund the wLEZ header account so it can pay fees for the one-time CreateToken call.
W_RAW "$DEPLOYER" wallet auth-transfer send --from "Public/$F" --to "Public/$WLEZ_PROG" --amount 10000000 \
  2>&1 | grep -vE '^(Stored|Transaction data)' | cut -c1-200

# Write a local network profile so every CLI call reads program IDs and zone_id from the profile.
PROFILE=$WORK/local-profile.json
python3 - "$PROFILE" "$RPC" "$CHANNEL" "$ZONE" "$WLEZ_PROG" "$TOKEN_PROG" <<'PY'
import json, sys
out, rpc, chan, zone, wlez, token = sys.argv[1:7]
profile = {
    "name": "local-e2e",
    "lez_version": "0.4.1",
    "native_decimals": 0,
    "rpc": rpc,
    "channel_id": chan,
    "zone_id": zone,
    "programs": {
        "wlez_program": wlez,
        "token": token,
    },
}
with open(out, "w") as f:
    json.dump(profile, f, indent=2)
    f.write("\n")
PY

WLEZ_AS() {
  local w=$1; shift
  "$WLEZ_CLI" --network "$PROFILE" --wallet-home "$w" "$@"
}

VAULT_PDA=$("$WLEZ_CLI" --network "$PROFILE" pdas --json \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["vault_pda"])')
[ -n "$VAULT_PDA" ] || fail "failed to derive vault_pda"

check_status() {
  local expected_supply=$1 acct=${2:-} expected_wlez=${3:-}
  local args=(--network "$PROFILE" status --json)
  [ -n "$acct" ] && args+=(--account "$acct")
  "$WLEZ_CLI" "${args[@]}" > "$WORK/status.json"
  python3 - "$WORK/status.json" "$expected_supply" "$expected_wlez" <<'PY'
import json, sys

d = json.load(open(sys.argv[1]))
want_supply = int(sys.argv[2])
want_wlez = int(sys.argv[3]) if sys.argv[3] else None

assert d["initialized"] is True, f"not initialized: {d}"
assert d["vault_native_lez"] == d["wlez_total_supply"], f"INVARIANT BROKEN: {d}"
assert d["invariant_ok"] is True, f"invariant_ok false: {d}"
assert d["wlez_total_supply"] == want_supply, f"supply {d['wlez_total_supply']} != {want_supply}"
assert d["mint_authority"] == d["definition_pda"], f"mint_authority mismatch: {d}"
if want_wlez is not None:
    got = d["account"]["wlez_balance"]
    assert got == want_wlez, f"account wlez_balance {got} != {want_wlez}"
print(f"status OK: vault={d['vault_native_lez']} supply={d['wlez_total_supply']} invariant=OK")
PY
}

native_balance() {
  "$WLEZ_CLI" --network "$PROFILE" status --account "$1" --json \
    | python3 -c 'import json,sys; print(json.load(sys.stdin)["account"]["native_lez"])'
}

say "4. dry-run and create-token (write-once, total_supply = 0, mint_authority = definition_pda)"
WLEZ_AS "$DEPLOYER" --dry-run --json create-token --name wLEZ > "$WORK/create-dry.json"
python3 - "$WORK/create-dry.json" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
assert d["dry_run"] is True and d["sent"] is False, d
assert d["plan"]["action"] == "create-token", d
assert d["fee_estimate"] is not None, f"expected live fee estimate: {d}"
assert d["fee_estimate"]["revert_reason"] is None, f"dry run reverted: {d}"
print(f"create-token dry-run OK (fee_at_head={d['fee_estimate']['fee_at_head']})")
PY

# Verify dry-run left the program uninitialized on chain.
"$WLEZ_CLI" --network "$PROFILE" status --json > "$WORK/status-pre.json"
python3 - "$WORK/status-pre.json" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
assert d["initialized"] is False, f"dry-run mutated chain state: {d}"
PY

WLEZ_AS "$DEPLOYER" --yes create-token --name wLEZ
check_status 0

say "5. two users (Alice and Bob) wrap and unwrap in turns; invariant checked after every step"
# Verify wrap --dry-run simulates cleanly and touches nothing on chain.
WLEZ_AS "$ALICE_WALLET" --dry-run --json wrap 4000000 --from "$ALICE" > "$WORK/wrap-dry.json"
python3 - "$WORK/wrap-dry.json" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
assert d["dry_run"] is True and d["sent"] is False, d
assert d["plan"]["action"] == "wrap" and d["plan"]["amount"] == 4000000, d
assert d["fee_estimate"] is not None and d["fee_estimate"]["revert_reason"] is None, d
print(f"wrap dry-run OK (fee_at_head={d['fee_estimate']['fee_at_head']})")
PY
check_status 0 "$ALICE" 0

# Non-interactive write without --yes must refuse and touch nothing.
if WLEZ_AS "$ALICE_WALLET" wrap 4000000 --from "$ALICE" </dev/null >"$WORK/no-yes.log" 2>&1; then
  fail "non-interactive wrap without --yes was accepted"
fi
check_status 0 "$ALICE" 0

WLEZ_AS "$ALICE_WALLET" --yes wrap 4000000 --from "$ALICE"
check_status 4000000 "$ALICE" 4000000

WLEZ_AS "$BOB_WALLET" --yes wrap 7500000 --from "$BOB"
check_status 11500000 "$BOB" 7500000

WLEZ_AS "$ALICE_WALLET" --yes unwrap 1500000 --from "$ALICE"
check_status 10000000 "$ALICE" 2500000

ALICE_NATIVE_BEFORE=$(native_balance "$ALICE")
WLEZ_AS "$BOB_WALLET" --yes unwrap 3000000 --from "$BOB" --to "$ALICE"
check_status 7000000 "$BOB" 4500000
ALICE_NATIVE_AFTER=$(native_balance "$ALICE")
[ "$ALICE_NATIVE_AFTER" -eq $((ALICE_NATIVE_BEFORE + 3000000)) ] \
  || fail "Alice native LEZ did not increase by 3000000 ($ALICE_NATIVE_BEFORE -> $ALICE_NATIVE_AFTER)"
echo "unwrap to third party OK: Alice native LEZ $ALICE_NATIVE_BEFORE -> $ALICE_NATIVE_AFTER (+3000000)"

say "6. refusal checks: over-unwrap, wrap 0, unwrap 0, unwrap another user's wLEZ, unwrap to vault, repeat create-token"
if WLEZ_AS "$ALICE_WALLET" --yes unwrap 2500001 --from "$ALICE"; then
  fail "over-unwrap was accepted"
fi
check_status 7000000 "$ALICE" 2500000

if WLEZ_AS "$ALICE_WALLET" --yes wrap 0 --from "$ALICE"; then
  fail "wrap 0 was accepted"
fi
check_status 7000000 "$ALICE" 2500000

if WLEZ_AS "$ALICE_WALLET" --yes unwrap 0 --from "$ALICE"; then
  fail "unwrap 0 was accepted"
fi
check_status 7000000 "$ALICE" 2500000

# Bob's wallet refuses locally because Alice's signing key is not in Bob's wallet.
if WLEZ_AS "$BOB_WALLET" --yes unwrap 1000 --from "$ALICE" --to "$BOB"; then
  fail "Bob unwrapped Alice's wLEZ without Alice's key"
fi
check_status 7000000 "$ALICE" 2500000

# Bob signs as Bob (--as-account) and submits on-chain; program/runtime must refuse.
if WLEZ_AS "$BOB_WALLET" --yes unwrap 1000 --from "$ALICE" --to "$BOB" --as-account "$BOB"; then
  fail "unauthorized on-chain unwrap of Alice's wLEZ signed by Bob was accepted"
fi
check_status 7000000 "$ALICE" 2500000

if WLEZ_AS "$ALICE_WALLET" --yes unwrap 1000 --from "$ALICE" --to "$VAULT_PDA"; then
  fail "unwrap to vault_pda was accepted"
fi
check_status 7000000 "$ALICE" 2500000

if WLEZ_AS "$DEPLOYER" --yes create-token --name wLEZ2; then
  fail "second create-token was accepted"
fi
check_status 7000000

say "7. unwind to 0 and re-verify invariant"
WLEZ_AS "$ALICE_WALLET" --yes unwrap 2500000 --from "$ALICE"
check_status 4500000 "$ALICE" 0

WLEZ_AS "$BOB_WALLET" --yes unwrap 4500000 --from "$BOB"
check_status 0 "$BOB" 0

echo
echo "ALL wLEZ E2E CHECKS PASSED"
