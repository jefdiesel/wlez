# wLEZ — Wrapped Native LEZ for LEZ v0.4.1

`wLEZ` wraps native LEZ into a standard fungible token on Logos's token program backed **1:1 in base units** by native LEZ held in a program-controlled custody vault PDA — the LEZ equivalent of Ethereum's WETH.

Because Logos's AMM pairs two tokens of the token program (and cannot hold native LEZ directly), `wLEZ` lets pools such as **JEF/wLEZ** run on Logos's AMM unchanged.

## Live on the LEZ v0.4.1 testnet

Deployed 2026-12-12 as an **immutable** program: no upgrade key, no admin, no fees. Wrap and unwrap both work live; `wlez --network testnet status` shows `initialized` and `invariant: OK` (vault LEZ = wLEZ supply).

| | |
|---|---|
| wLEZ program (header) | `H3r2yznjxYYt37tESXCtXUF1PG5DNDoVPUDiyE9Uzjsd` |
| wLEZ token (definition) | `Bd8TwAkxWSjVS28vHhcDUQa4S4WjhAiuzHF95ES3L8PN` |
| Vault (holds the native LEZ) | `H8M7cUoLumUcdyYBcSRSydLWMfecdN2kTes1vzhXKqAX` |
| Settings | `DCwGkYGFkZffoaXh1AqhWCfeFdk5jTvBHaPspdPmncYK` |
| Burn holding | `ChQ1zeDnrihn3rZ5Vh6jutmQZbSofQmJaYwzPc7dinT1` |
| Token program (Logos's) | `FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y` |
| Image id | `ebbf0a1c22093fb213802f6bfbd8e2165c1ecfe3367b2e229883e2f2067c8387` (reproducible build, checked by CI on two runners) |
| LNS name | `wlez` (its `token` entry holds the definition id above) |

Example live unwrap: tx `cb924e98c1211f8b31234879942dbc40e2dc11a971cfec4cc8070f0605191ea0`, block 20630.

`3qy6Eppop4j6dxPHt1vGWjLBgc9SfTFxWpYsaZZJXJ4R` is an accidental second copy of the same program from the deploy. It was never initialized and has no token: ignore it.

## How it works

- **`CreateToken` (write-once):** Called once by the deployed program header account. Creates the `wLEZ` token definition (`total_supply = 0`, `mint_authority = Some(definition_pda)`), initializes the program-owned `burn_holding_pda`, admits `vault_pda`, and writes the immutable `Settings` PDA. After this single call, no account — including the deployer — has admin privileges.
- **`Wrap(from, to_holding, amount)`:** Moves `amount` native LEZ from `from` into `vault_pda` and mints `amount` `wLEZ` into `to_holding` in a single atomic transaction (auto-initializing `to_holding` if its owner signed). Synchronous `ReadState` checks force promotion of the async native credit and verify the destination holding.
- **`Unwrap(from_holding, to, amount)`:** Transfers `amount` genuine `wLEZ` from `from_holding` into `burn_holding_pda` (where the token program rejects any non-`wLEZ` token), synchronously burns `amount` from `burn_holding_pda` (reducing `total_supply` synchronously), and releases `amount` native LEZ from `vault_pda` to `to` via `native_token::custody_transfer` — all in one atomic transaction.
- **Invariant:** `vault_pda` native LEZ balance `==` `wLEZ` `total_supply` after every wrap and unwrap.

See [docs/DESIGN.md](docs/DESIGN.md) for the full actor-model design review with `file:line` references.

## Workspace layout

| Path | Description |
|---|---|
| `core/` (`wlez-core`) | Instructions, state, PDA derivations, validation rules, events, and unit tests |
| `program/` (`wlez-program`) | Guest handler (`wlez_program::handle`) plus multi-program `WholeExecution` tests |
| `methods/` (`wlez-methods`) | RISC Zero guest builds (`wlez_guest` and `token_guest`) |
| `cli/` (`wlez-cli`) | `wlez` CLI with real LEZ v0.4.1 `WalletCore` signing/sending (`create-token`, `wrap`, `unwrap`, `status`, `pdas`, `image-id`, `wallet`) |
| `networks/` | Network profiles (`lez-testnet.json`, `local.json`, `lez-versions.json`); CLI reads program IDs and zone pins from profiles, never hard-coded |
| `deploy/` | Resumable testnet deploy script (`deploy-testnet.sh`), image-ID pin file (`expected-image-ids.txt`), and stdlib helper (`lib.py`) |
| `e2e/` (`wlez-e2e`) | Full-guest `lee::V03State` tests, `wlez-local-chain`, and `e2e/wlez-e2e.sh` |
| `vendor/lez-programs-token/` | Vendored LEZ v0.4.1 fungible token program (`token_core` + `token_program`) |
| `tools/lez-test-key.sh` | Run-time fetcher for LEZ's published local-test genesis key (local chains only) |

## Building and testing

```bash
# Fast host unit tests (core validation + multi-actor WholeExecution + CLI args/profiles/dry-run)
cargo test -p wlez-core -p wlez-program -p wlez-cli

# Deploy helper self-test (offline, Python stdlib only)
python3 deploy/lib.py self-test

# Build the CLI
cargo build --release -p wlez-cli

# Build the RISC-V guests (requires risc0 toolchain matching LEZ v0.4.1)
cargo build --release -p wlez-methods

# Run full compiled RISC-V guest integration tests on lee::V03State (dev mode)
RISC0_DEV_MODE=1 cargo test -p wlez-e2e --features guests

# Build the in-process standalone local sequencer and run the full CLI e2e test
cargo build --release -p wlez-e2e --features chain --bin wlez-local-chain
CHAIN_BIN=target/release/wlez-local-chain \
SEQ_CONFIG=<LEZ-v0.4.1>/lez/sequencer/service/networks/local.json \
WLEZ_CLI=target/release/wlez \
WLEZ_ELF=<path/to/wlez_guest.bin> \
TOKEN_ELF=<path/to/token_guest.bin> \
WORK=/tmp/wlez-e2e \
  bash e2e/wlez-e2e.sh
```

## Using the `wlez` CLI

`wlez` signs and broadcasts transactions directly through the user's LEZ v0.4.1 wallet (`WalletCore`), with zone-bound signing (`verify_zone` against `getZoneId`), live dry-run fee estimation, and block-inclusion polling.

Program IDs and sequencer settings come from network profiles (`--network testnet`, `--network local`, or `--network <path/to/profile.json>`), with optional overrides (`--rpc`, `--program`, `--zone-id`, `--gas-limit`). Point at your LEZ v0.4.1 wallet with `--wallet-home <dir>` (or `LEE_WALLET_HOME_DIR`); encrypted wallets read `LEE_WALLET_PASSWORD` (or prompt interactively) and never print keys, seeds, or passwords.

Every write command (`create-token`, `wrap`, `unwrap`) supports:
- **`--dry-run`**: shows the exact transaction to be signed (accounts, signers, amounts, Borsh instruction, and live fee estimate when `--wallet-home` + RPC are provided) and sends nothing.
- **`--yes` (`-y`)**: signs, broadcasts, waits for block inclusion, checks the tx did not revert, and prints the tx hash, block, vault/supply invariant, and updated balances.
- Without `--dry-run` or `--yes`: simulates first, prints the exact preview, and asks for a typed `yes` on an interactive terminal (refusing to broadcast non-interactively).

```bash
# Print deterministic PDAs (settings, vault, definition, burn_holding)
wlez --network testnet pdas

# Read on-chain status, vault balance, total supply, and invariant check
wlez --network testnet status
wlez --network testnet status --account <ACCOUNT_ID> --json

# Dry run wrapping 1,000,000 native LEZ (shows accounts, amounts, fee estimate; sends nothing)
wlez --network testnet --wallet-home <WALLET_DIR> --dry-run wrap 1000000 --from <ACCOUNT_ID>

# Wrap 1,000,000 native LEZ into wLEZ on your own account
wlez --network testnet --wallet-home <WALLET_DIR> --yes wrap 1000000 --from <ACCOUNT_ID>

# Wrap into a separate holding account (e.g. if your main account already holds JEF)
wlez --network testnet --wallet-home <WALLET_DIR> --yes wrap 1000000 \
  --from <LEZ_ACCOUNT_ID> --holding <WLEZ_HOLDING_ID> --init-holding

# Unwrap 500,000 wLEZ back to native LEZ (defaults --to to --from)
wlez --network testnet --wallet-home <WALLET_DIR> --yes unwrap 500000 --from <WLEZ_HOLDING_ID>
wlez --network testnet --wallet-home <WALLET_DIR> --yes unwrap 500000 --from <WLEZ_HOLDING_ID> --to <RECIPIENT_ID>

# Compute RISC Zero image ID and 96 KiB segment count offline
wlez image-id <path/to/wlez_guest.bin>

# Pass through to the embedded LEZ v0.4.1 wallet CLI
wlez --network testnet --wallet-home <WALLET_DIR> wallet account list
```

## Deploying to the LEZ v0.4.1 testnet

Official LEZ v0.4.1 testnet settings live in [networks/lez-testnet.json](networks/lez-testnet.json):
- **RPC:** `https://testnet.lez.logos.co`
- **Channel ID:** `0404040404040404040404040404040404040404040404040404040404040404`
- **Zone ID:** `52a0e23142834d7fd34215a14622015982d3c0b2e5c0252a74addf9bb6671bcb`
- **Official Token Program:** `FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y`
- **`programs.wlez_program`:** `H3r2yznjxYYt37tESXCtXUF1PG5DNDoVPUDiyE9Uzjsd` (live, see above). The steps below are only for deploying your own copy.

### Steps

1. **Build the reproducible guest ELF and pin its image ID:**
   ```bash
   RISC0_USE_DOCKER=1 cargo build --release -p wlez-methods
   wlez image-id <path/to/wlez_guest.bin>
   shasum -a 256 <path/to/wlez_guest.bin>
   ```
   Record `wlez_image_id` and `wlez_elf_sha256` in `deploy/expected-image-ids.txt`. `deploy/deploy-testnet.sh --send` refuses to broadcast unless the ELF matches this file.
2. **Prepare the deployer wallet** (a mode-700 directory with its password in a mode-600 file, never printed) and fund its payer account on testnet.
3. **Dry run first (default — sends nothing and creates no accounts):**
   Two settings are fixed forever and have **no default**: `IMMUTABLE=0|1` and `TOKEN_NAME=...`. The script refuses to run without both.
   ```bash
   IMMUTABLE=1 TOKEN_NAME=wLEZ \
   PAYER=<PAYER_ACCOUNT_ID> \
   WLEZ_CLI=target/release/wlez \
   WLEZ_ELF=<path/to/wlez_guest.bin> \
   LEE_WALLET_HOME_DIR=<DEPLOYER_WALLET_DIR> \
   LEE_WALLET_PASSWORD_FILE=<MODE_600_PASSWORD_FILE> \
     bash deploy/deploy-testnet.sh
   ```
4. **Broadcast with `--send`:**
   Pass `--send` with the same environment. The script verifies the chain's channel, zone, and LEZ version (`0.4.1`), checks the image gate, prints back all fixed-forever parameters, and requires a typed `yes` before broadcasting. It is resumable across `accounts`, `deploy-wlez`, `create-token`, and `verify`:
   ```bash
   IMMUTABLE=1 TOKEN_NAME=wLEZ \
   PAYER=<PAYER_ACCOUNT_ID> \
   WLEZ_CLI=target/release/wlez \
   WLEZ_ELF=<path/to/wlez_guest.bin> \
   LEE_WALLET_HOME_DIR=<DEPLOYER_WALLET_DIR> \
   LEE_WALLET_PASSWORD_FILE=<MODE_600_PASSWORD_FILE> \
     bash deploy/deploy-testnet.sh --send
   ```
5. **Publish the deployed program ID:**
   `deploy/deploy-testnet.sh` writes `deploy/state/deployed-ids.env` and `deploy/state/lez-testnet.json` (public IDs only). Copy `programs.wlez_program` into `networks/lez-testnet.json` and verify read-back:
   ```bash
   wlez --network testnet status
   ```
   Confirm `status: initialized`, `token_program: FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y`, `mint_authority == definition_pda`, `vault_native_lez: 0`, `wlez_supply: 0`, and `invariant: OK`.

### Fixed-forever parameters

Once deployed with `IMMUTABLE=1` (`--immutable`) and initialized via `CreateToken`, **every parameter below is fixed forever** (no admin key exists in state, and no update/rename/authority-rotation instruction exists):

| Parameter | Where it is fixed | Notes |
|---|---|---|
| **wLEZ program ID & bytecode (`image_id`)** | Program loader `ProgramHeader` (`immutable: true`) | Code cannot be replaced once marked immutable. |
| **Pinned `token_program` ID** | `settings_pda` (`WlezState::Settings`) | Write-once; cannot be retargeted to another token program. |
| **wLEZ `definition_pda` address** | Derived from `(wlez_program, sha256(b"/wlez/v1/definition"))` | Deterministic public PDA. |
| **`vault_pda`, `settings_pda`, `burn_holding_pda` addresses** | Derived from `wlez_program` and constant `/wlez/v1/*` seeds | Deterministic public PDAs. |
| **Token `name`** (e.g. `"wLEZ"`) | `TokenDefinition.name` and `Settings.name` | Token program has no rename instruction. |
| **`mint_authority`** | `Some(definition_pda)` on `TokenDefinition` | `wlez` never emits `SetAuthority`; only `Wrap` mints. |
| **Conversion rate** | Hardcoded 1:1 in base units in guest bytecode | Zero fees, no admin, no pause/freeze switch. |

## Known limits

- **One token per account on Logos's token program:** Each account ID holds at most one `TokenHolding` under a given `token_program`. Users who already hold another token (e.g. JEF) on their primary account should wrap into a dedicated holding account (`--holding <id> --init-holding`) or ATA.
- **Public-account primary flow:** `Wrap` and `Unwrap` target public PDAs (`settings_pda`, `vault_pda`, `definition_pda`, `burn_holding_pda`). Unwrapping native LEZ to a brand-new, unadmitted public `to` account requires that `to` be admitted first (e.g. funded or opened by its initial key) before declaring `(to, NATIVE)` in `public_context`. Private accounts are refused by the CLI.
- **Unsolicited direct transfers ("donations"):** Native LEZ sent directly to `vault_pda` outside `Wrap` cannot be prevented by the protocol and sits as excess backing (`vault_lez > total_supply`) with no withdrawal path; it does **not** break or DoS `Wrap`/`Unwrap`. Similarly, `wLEZ` transferred directly to `burn_holding_pda` outside `Unwrap` is permanently stranded (still backed 1:1 in `vault_pda`) and cannot be stolen or used to DoS `Unwrap`.
- **Immutability requires `IMMUTABLE=1` (`--immutable`):** If deployed with `IMMUTABLE=0` on testnet for staging, the program header key in the deployer wallet can still upgrade the ELF via `program-loader update`. A trustless deployment must use `IMMUTABLE=1`.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
