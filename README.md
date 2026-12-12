# wLEZ — Wrapped Native LEZ for LEZ v0.4.1

`wLEZ` wraps native LEZ into a standard fungible token on Logos's token program backed **1:1 in base units** by native LEZ held in a program-controlled custody vault PDA — the LEZ equivalent of Ethereum's WETH.

Because Logos's AMM pairs two tokens of the token program (and cannot hold native LEZ directly), `wLEZ` lets pools such as **JEF/wLEZ** run on Logos's AMM unchanged.

## How it works

- **`CreateToken` (write-once):** Called once by the deployed program header account. Creates the `wLEZ` token definition (`total_supply = 0`, `mint_authority = Some(definition_pda)`), initializes the program-owned `burn_holding_pda`, admits `vault_pda`, and writes the immutable `Settings` PDA. After this single call, no account — including the deployer — has admin privileges.
- **`Wrap(from, to_holding, amount)`:** Moves `amount` native LEZ from `from` into `vault_pda` and mints `amount` `wLEZ` into `to_holding` in a single atomic transaction (auto-initializing `to_holding` if its owner signed). Synchronous `ReadState` checks force promotion of the async native credit and verify the destination holding.
- **`Unwrap(from_holding, to, amount)`:** Transfers `amount` genuine `wLEZ` from `from_holding` into `burn_holding_pda` (where the token program rejects any non-`wLEZ` token), synchronously burns `amount` from `burn_holding_pda` (reducing `total_supply` synchronously), and releases `amount` native LEZ from `vault_pda` to `to` via `native_token::custody_transfer` — all in one atomic transaction.
- **Invariant:** `vault_pda` native LEZ balance `==` `wLEZ` `total_supply` after every wrap and unwrap.

See [neon-job/DESIGN.md](neon-job/DESIGN.md) for the full actor-model design review with `file:line` references.

## Workspace layout

| Path | Description |
|---|---|
| `core/` (`wlez-core`) | Instructions, state, PDA derivations, validation rules, events, and unit tests |
| `program/` (`wlez-program`) | Guest handler (`wlez_program::handle`) plus multi-program `WholeExecution` tests |
| `methods/` (`wlez-methods`) | RISC Zero guest builds (`wlez_guest` and `token_guest`) |
| `cli/` (`wlez-cli`) | `wlez` CLI (`create-token`, `wrap`, `unwrap`, `status`, `pdas`) |
| `e2e/` (`wlez-e2e`) | Full-guest `lee::V03State` tests, `wlez-local-chain`, and `e2e/wlez-e2e.sh` |
| `vendor/lez-programs-token/` | Vendored LEZ v0.4.1 fungible token program (`token_core` + `token_program`) |
| `tools/lez-test-key.sh` | Run-time fetcher for LEZ's published local-test genesis key (local chains only) |

## Building and testing

```bash
# Fast host unit tests (core validation + full multi-actor LEZ WholeExecution engine + CLI)
cargo test -p wlez-core -p wlez-program -p wlez-cli

# Build the CLI
cargo build --release -p wlez-cli

# Build the RISC-V guests (requires risc0 toolchain matching LEZ v0.4.1)
cargo build --release -p wlez-methods

# Run full compiled RISC-V guest integration tests on lee::V03State (dev mode)
RISC0_DEV_MODE=1 cargo test -p wlez-e2e --features guests

# Run the standalone LEZ v0.4.1 sequencer end-to-end script
bash e2e/wlez-e2e.sh
```

## Using the `wlez` CLI

Set `WLEZ_RPC` and `WLEZ_PROGRAM` (or pass `--rpc` and `--program`):

```bash
# Print deterministic PDAs (settings, vault, definition, burn_holding)
wlez --program <WLEZ_PROGRAM_ID> pdas

# Read on-chain status, vault balance, total supply, and invariant check
wlez --rpc https://testnet.lez.logos.co --program <WLEZ_PROGRAM_ID> status
wlez --rpc https://testnet.lez.logos.co --program <WLEZ_PROGRAM_ID> status --account <ACCOUNT_ID> --json

# One-time token creation (must be signed by the wLEZ program header key)
wlez --rpc <RPC> --program <WLEZ_PROGRAM_ID> create-token \
  --token-program FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y \
  --name wLEZ

# Wrap 1,000,000 native LEZ into wLEZ on your own account
wlez --rpc <RPC> --program <WLEZ_PROGRAM_ID> wrap 1000000 --from <ACCOUNT_ID>

# Wrap into a separate holding account (e.g. if your main account already holds JEF)
wlez --rpc <RPC> --program <WLEZ_PROGRAM_ID> wrap 1000000 \
  --from <LEZ_ACCOUNT_ID> --holding <WLEZ_HOLDING_ID> --init-holding

# Unwrap 500,000 wLEZ back to native LEZ (defaults --to to --from)
wlez --rpc <RPC> --program <WLEZ_PROGRAM_ID> unwrap 500000 --from <WLEZ_HOLDING_ID>
wlez --rpc <RPC> --program <WLEZ_PROGRAM_ID> unwrap 500000 --from <WLEZ_HOLDING_ID> --to <RECIPIENT_ID>
```

Use `--dry-run` (optionally with `--json`) to inspect the exact root actor, declared `(account_id, program_account_id)` actor list, signer flags, and Borsh-encoded `Instruction` hex without submitting. Pass `--submit-cmd <cmd>` (or set `WLEZ_SUBMIT_CMD`) to submit JSON transaction plans through a LEZ v0.4.1 wallet wrapper.

## Deploying to the LEZ v0.4.1 testnet

Official LEZ v0.4.1 testnet endpoints (from `networks/lez-testnet.json`):
- **RPC:** `https://testnet.lez.logos.co`
- **Official Token Program:** `FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y`

### Steps

1. **Build the reproducible guest ELF:**
   ```bash
   RISC0_USE_DOCKER=1 cargo build --release -p wlez-methods
   ```
   Locate `wlez_guest.bin` under `target/riscv-guest/` and verify its SHA-256 and image ID.
2. **Create a fresh program header account and segment accounts** in your deployer wallet (one segment per 96 KiB of ELF).
3. **Deploy through the program loader:**
   ```bash
   wallet program-loader deploy \
     --elf <path/to/wlez_guest.bin> \
     --header Public/<WLEZ_PROGRAM_ID> \
     --segments Public/<SEG1> ... \
     --payer Public/<PAYER_ID> \
     --immutable
   ```
   *(Omit `--immutable` only if you intentionally want an updatable staging deployment on testnet; a trustless deployment MUST pass `--immutable` so the program header can never be upgraded.)*
4. **Fund the program header account** with enough native LEZ to pay the transaction fee for the one-time `CreateToken` transaction (e.g. `1_000_000` base units):
   ```bash
   wallet auth-transfer send --from Public/<PAYER_ID> --to Public/<WLEZ_PROGRAM_ID> --amount 1000000
   ```
5. **Run `CreateToken` once** (signed by `<WLEZ_PROGRAM_ID>`):
   ```bash
   wlez --rpc https://testnet.lez.logos.co --program <WLEZ_PROGRAM_ID> create-token \
     --token-program FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y \
     --name wLEZ
   ```
6. **Verify on-chain read-back:**
   ```bash
   wlez --rpc https://testnet.lez.logos.co --program <WLEZ_PROGRAM_ID> status
   ```
   Confirm `status: initialized`, `token_program: FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y`, `mint_authority == definition_pda`, `vault_native_lez: 0`, `wlez_supply: 0`, and `invariant: OK`.

### Fixed-forever parameters

Once deployed with `--immutable` and initialized via `CreateToken`, **every parameter below is fixed forever** (no admin key exists in state, and no update/rename/authority-rotation instruction exists):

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
- **Public-account primary flow:** `Wrap` and `Unwrap` target public PDAs (`settings_pda`, `vault_pda`, `definition_pda`, `burn_holding_pda`). Unwrapping native LEZ to a brand-new, unadmitted public `to` account requires that `to` be admitted first (e.g. funded or opened by its initial key) before declaring `(to, NATIVE)` in `public_context`.
- **Unsolicited direct transfers ("donations"):** Native LEZ sent directly to `vault_pda` outside `Wrap` cannot be prevented by the protocol and sits as excess backing (`vault_lez > total_supply`) with no withdrawal path; it does **not** break or DoS `Wrap`/`Unwrap`. Similarly, `wLEZ` transferred directly to `burn_holding_pda` outside `Unwrap` is permanently stranded (still backed 1:1 in `vault_pda`) and cannot be stolen or used to DoS `Unwrap`.
- **CLI submission bridge:** `wlez status` queries LEZ v0.4.1 JSON-RPC directly (`getAccountView`), while `create-token`, `wrap`, and `unwrap` build verified transaction plans and submit through `--submit-cmd` / `WLEZ_SUBMIT_CMD` until the `logos-execution-zone` v0.4.1 `wallet` crate submission call is wired directly on the build host.
- **Immutability requires `--immutable`:** If deployed updatable on testnet for iteration, the program header key can still upgrade the ELF via `program-loader update` until `--immutable` is finalized.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
