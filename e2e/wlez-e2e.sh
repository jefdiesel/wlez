#!/usr/bin/env bash
# End-to-end test for wrapped LEZ (wLEZ) against a fresh standalone LEZ v0.4.1 sequencer.
# Modelled on reference/names-core/wallet-e2e.sh.
#
# Never hard-codes any key: the funder is LEZ's published local-test genesis account fetched
# at run time via tools/lez-test-key.sh. Never point this script at a public network.
#
# Required environment variables:
#   SEQ_BIN         sequencer_service built with `--features standalone` at LEZ v0.4.1
#   SEQ_CONFIG      LEZ v0.4.1 networks/local.json
#   WALLET_BIN      LEZ v0.4.1 wallet CLI (e.g. `wallet` or `names wallet` wrapper)
#   WLEZ_CLI        the `wlez` CLI (cargo build --release -p wlez-cli)
#   WLEZ_ELF        wlez_guest.bin (from cargo build -p wlez-methods)
#   TOKEN_ELF       token_guest.bin (from cargo build -p wlez-methods)
#   WLEZ_SUBMIT_CMD command reading a `wlez` JSON TxPlan on stdin and submitting it to $RPC
#   WORK            a new, empty directory for the chain state and throwaway wallets
#
# Optional environment variables:
#   LEZ_REPO        local checkout of logos-execution-zone at v0.4.1 (used by lez-test-key.sh)
#   RPC_PORT        loopback JSON-RPC port (default 3230)
#   METRICS_PORT    loopback metrics port (default 9230)
set -euo pipefail

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)

for v in SEQ_BIN SEQ_CONFIG WALLET_BIN WLEZ_CLI WLEZ_ELF TOKEN_ELF WLEZ_SUBMIT_CMD WORK; do
  [ -n "${!v:-}" ] || { echo "set $v" >&2; exit 2; }
done
for f in "$SEQ_BIN" "$SEQ_CONFIG" "$WALLET_BIN" "$WLEZ_CLI" "$WLEZ_ELF" "$TOKEN_ELF"; do
  [ -f "$f" ] || { echo "no such file: $f" >&2; exit 2; }
done

RPC_PORT=${RPC_PORT:-3230}
METRICS_PORT=${METRICS_PORT:-9230}
RPC=http://127.0.0.1:$RPC_PORT
SEGMENT=$((96 * 1024)) # program_loader_core::MAX_SEGMENT_DATA_LEN

# Fetch LEZ's published local-test key at run time (never hard-coded).
LOCAL_TEST_KEY=$(bash "$REPO_ROOT/tools/lez-test-key.sh" PRIVATE_KEY_PUB_ACC_A)

rpc() {
  curl -sf -m 10 -X POST "$RPC" -H 'Content-Type: application/json' \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":${2:-[]}}"
}
say() { echo; echo "## $(date -u +%H:%M:%S) $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
id_of() { grep -oE "$1/[1-9A-HJ-NP-Za-km-z]{32,44}" | head -1 | cut -d/ -f2; }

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
    kill "$SEQ_PID" 2>/dev/null || true
    wait "$SEQ_PID" 2>/dev/null || true
    echo "sequencer stopped"
  fi
}
trap cleanup EXIT

say "1. boot fresh standalone LEZ v0.4.1 sequencer on $RPC"
export RISC0_DEV_MODE=${RISC0_DEV_MODE:-1}
"$SEQ_BIN" setup "$WORK/seq" --config "$SEQ_CONFIG" \
  --funding-public-key 0101010101010101010101010101010101010101010101010101010101010100 \
  --create-channel \
  > "$WORK/seq-setup.log" 2>&1 || { cat "$WORK/seq-setup.log"; fail "sequencer setup"; }

RUST_LOG=warn "$SEQ_BIN" start "$WORK/seq" \
  --rpc-listen-address "127.0.0.1:$RPC_PORT" \
  --metrics-listen-address "127.0.0.1:$METRICS_PORT" \
  >> "$WORK/sequencer.log" 2>&1 < /dev/null &
SEQ_PID=$!
for _ in $(seq 1 60); do rpc getLastBlockId >/dev/null 2>&1 && break; sleep 2; done
rpc getLastBlockId >/dev/null || { tail -40 "$WORK/sequencer.log"; fail "sequencer did not answer"; }
echo "sequencer up (pid $SEQ_PID)"

export LEE_WALLET_PASSWORD=
export WLEZ_RPC=$RPC
MAIN=$WORK/wallet
mkdir -p "$MAIN"
cat > "$MAIN/wallet_config.json" <<EOF
{
  "gas_limit": 2000000,
  "fee_headroom_blocks": 5,
  "seq_block_poll_max_amount": 100,
  "seq_poll_max_retries": 5,
  "seq_poll_timeout": "12s",
  "seq_tx_poll_max_blocks": 5,
  "sequencer": { "sequencer_addr": "$RPC/" }
}
EOF

W() { LEE_WALLET_HOME_DIR=$MAIN "$WALLET_BIN" "$@"; }
new_public() { W account new public | id_of Public; }
transfer() {
  W auth-transfer send --from "Public/$1" --to "Public/$2" --amount "$3" \
    | grep -vE '^(Stored|Transaction data)' | cut -c1-200
}
deploy_program() {
  local elf=$1 size count header segs=() i
  size=$(wc -c < "$elf" | tr -d ' ')
  count=$(( (size + SEGMENT - 1) / SEGMENT ))
  header=$(new_public)
  for i in $(seq 1 "$count"); do segs+=("Public/$(new_public)"); done
  echo "deploying $(basename "$elf") ($size bytes, $count segments) at $header" >&2
  W program-loader deploy --elf "$elf" --header "Public/$header" --segments "${segs[@]}" --payer "Public/$F" \
    | grep -vE '^(Stored|Transaction data)' | cut -c1-200 >&2
  echo "$header"
}

check_status() {
  local expected_supply=$1 acct=${2:-} expected_wlez=${3:-}
  local args=(--rpc "$RPC" --program "$WLEZ_PROG" status --json)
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

say "2. create throwaway accounts and fund from LEZ local-test genesis account"
F=$(W account import public --secret "$LOCAL_TEST_KEY" | id_of Public)
unset LOCAL_TEST_KEY
[ -n "$F" ] || fail "import of local-test account"
ALICE=$(new_public)
BOB=$(new_public)
echo "F=$F  ALICE=$ALICE  BOB=$BOB"
transfer "$F" "$ALICE" 50000000
transfer "$F" "$BOB" 50000000

say "3. deploy token_guest and wlez_guest through the program loader"
TOKEN_PROG=$(deploy_program "$TOKEN_ELF")
WLEZ_PROG=$(deploy_program "$WLEZ_ELF")
export WLEZ_PROGRAM=$WLEZ_PROG
export WLEZ_TOKEN_PROGRAM=$TOKEN_PROG
echo "TOKEN_PROG=$TOKEN_PROG  WLEZ_PROG=$WLEZ_PROG"

# Fund the wLEZ header account so it can pay fees for the one-time CreateToken call.
transfer "$F" "$WLEZ_PROG" 10000000

say "4. create-token (write-once, total_supply = 0, mint_authority = definition_pda)"
"$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" create-token --token-program "$TOKEN_PROG" --name wLEZ
check_status 0

say "5. two users (Alice and Bob) wrap and unwrap in turns; invariant checked after every step"
"$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" wrap 4000000 --from "$ALICE"
check_status 4000000 "$ALICE" 4000000

"$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" wrap 7500000 --from "$BOB"
check_status 11500000 "$BOB" 7500000

"$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" unwrap 1500000 --from "$ALICE"
check_status 10000000 "$ALICE" 2500000

"$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" unwrap 3000000 --from "$BOB" --to "$ALICE"
check_status 7000000 "$BOB" 4500000

say "6. refusal checks: over-unwrap, unwrap another user's wLEZ, wrap 0, repeat create-token"
if "$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" unwrap 2500001 --from "$ALICE"; then
  fail "over-unwrap was accepted"
fi
check_status 7000000 "$ALICE" 2500000

if "$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" wrap 0 --from "$ALICE"; then
  fail "wrap 0 was accepted"
fi
check_status 7000000 "$ALICE" 2500000

# Attempt to unwrap Alice's wLEZ while signing only with Bob (submitter must honor WLEZ_SIGNER_OVERRIDE or omit Alice's signature).
if WLEZ_FORCE_SIGNER="$BOB" "$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" unwrap 1000 --from "$ALICE" --to "$BOB"; then
  fail "unauthorized unwrap of Alice's wLEZ was accepted"
fi
check_status 7000000 "$ALICE" 2500000

if "$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" create-token --token-program "$TOKEN_PROG" --name wLEZ2; then
  fail "second create-token was accepted"
fi
check_status 7000000

say "7. unwind to 0 and re-verify invariant"
"$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" unwrap 2500000 --from "$ALICE"
check_status 4500000 "$ALICE" 0

"$WLEZ_CLI" --rpc "$RPC" --program "$WLEZ_PROG" unwrap 4500000 --from "$BOB"
check_status 0 "$BOB" 0

echo
echo "ALL wLEZ E2E CHECKS PASSED"
