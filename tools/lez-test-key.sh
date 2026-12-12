#!/usr/bin/env bash
# Fetch LEZ v0.4.1's published local-test genesis key (for fresh standalone local chains ONLY;
# never hard-code a key in this repository and never use this key on a public network).
#
# Usage:
#   tools/lez-test-key.sh [KEY_NAME]   (default: PRIVATE_KEY_PUB_ACC_A)
#
# Sources (checked in order):
#   1. $LEZ_REPO/lez/testnet_initial_state (local checkout of logos-execution-zone at v0.4.1)
#   2. Raw file from logos-blockchain/logos-execution-zone tag v0.4.1 via curl
set -euo pipefail

KEY_NAME=${1:-PRIVATE_KEY_PUB_ACC_A}
LEZ_TAG=${LEZ_TAG:-v0.4.1}

extract_key() {
  python3 - "$KEY_NAME" <<'PY'
import re, sys

name = sys.argv[1]
src = sys.stdin.read()

# Match either a 64-hex string literal or a 32-byte array literal for `const <NAME>`.
m = re.search(rf"{re.escape(name)}[^=;]*=\s*\"([0-9a-fA-F]{{64}})\"", src)
if m:
    print(m.group(1).lower())
    sys.exit(0)

m = re.search(rf"{re.escape(name)}[^=;]*=\s*\[([^\]]+)\]", src, re.S)
if m:
    nums = [int(tok.strip().rstrip("u8_"), 0) for tok in m.group(1).split(",") if tok.strip()]
    if len(nums) == 32:
        print(bytes(nums).hex())
        sys.exit(0)

sys.exit(1)
PY
}

if [ -n "${LEZ_REPO:-}" ] && [ -d "$LEZ_REPO/lez/testnet_initial_state" ]; then
  while IFS= read -r f; do
    if key=$(extract_key < "$f" 2>/dev/null); then
      echo "$key"
      exit 0
    fi
  done < <(find "$LEZ_REPO/lez/testnet_initial_state" -type f -name '*.rs' | sort)
fi

for rel in \
  "lez/testnet_initial_state/src/lib.rs" \
  "lez/testnet_initial_state/src/main.rs"
do
  url="https://raw.githubusercontent.com/logos-blockchain/logos-execution-zone/${LEZ_TAG}/${rel}"
  if content=$(curl -sfL -m 15 "$url" 2>/dev/null); then
    if key=$(printf '%s' "$content" | extract_key 2>/dev/null); then
      echo "$key"
      exit 0
    fi
  fi
done

echo "could not locate ${KEY_NAME} in LEZ ${LEZ_TAG} (set LEZ_REPO to a v0.4.1 checkout)" >&2
exit 1
