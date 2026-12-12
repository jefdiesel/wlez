# wLEZ Build Report

## 1. What is built

- **Design review:** `neon-job/DESIGN.md` — verifies 1:1 `Wrap` and atomic `Unwrap` against LEZ v0.4.1's `Executor`, `native_token`, `token`, `token_mint_authority`, `stablecoin`, `amm`, `names-core`, and `vest`, with `file:line` citations.
- **Cargo workspace (`Cargo.toml`, `rust-toolchain.toml`, `LICENSE-MIT`, `LICENSE-APACHE`):** pinned to `logos-execution-zone` tag `v0.4.1` with the same `[patch.crates-io]` entries and symbol-stripping guest release profiles as `reference/vest`.
- **`core/` (`wlez-core`):**
  - `Instruction::{CreateToken, Wrap, Unwrap, ReadState}` and `Internal::{InitSettings, InitVault}`
  - `WlezState::{Settings(Settings), Vault}` (Borsh + serde)
  - Four deterministic public PDA derivations (`settings_pda`, `vault_pda`, `definition_pda`, `burn_holding_pda`) + `Pdas::derive`
  - Pure validation helpers (`validate_create_token`, `validate_wrap`, `validate_unwrap`, `check_backing_invariant`) and actor-declaration builders (`create_token_actors`, `wrap_actors`, `unwrap_actors`)
  - Program events (`wlez::TokenCreated`, `wlez::Wrapped`, `wlez::Unwrapped`) with LEZ 8-byte SHA-256 selectors (`core/src/event.rs`)
- **`program/` (`wlez-program`):**
  - Guest handler `wlez_program::handle` implementing write-once `CreateToken`, atomic `Wrap` (with optional auto-`InitializeHolding` and post-call `ReadState` promotion/verification checks), atomic `Unwrap` (transfer-to-`burn_holding_pda` -> synchronous `Burn` -> `native_token::custody_transfer`), and `ReadState`.
- **`methods/` (`wlez-methods`, `methods/wlez_guest`, `methods/token_guest`):**
  - RISC Zero guest entrypoints (`lee_core::actor_entrypoint!(raw ...)`) and `build.rs` supporting both native builds and reproducible Docker builds (`RISC0_USE_DOCKER=1`).
- **`vendor/lez-programs-token/`:**
  - Vendored LEZ v0.4.1 fungible token program (`token_core` + `token_program`) from `reference/lez-programs/programs/token/`, matching `reference/vest`'s layout so `token_guest` builds without external branch drift.
- **`cli/` (`wlez-cli`, binary `wlez`):**
  - `wlez create-token`, `wlez wrap`, `wlez unwrap`, `wlez status`, `wlez pdas`
  - Live LEZ v0.4.1 JSON-RPC read client (`cli/src/rpc.rs`, `getAccountView`) for `wlez status` (decoding `Settings`, `TokenDefinition`, `TokenHolding`, vault/user native LEZ balances, and checking `vault_native_lez == wlez_total_supply`) and auto-discovering `token_program` on `wrap`/`unwrap`
  - Verified transaction plan builder (`cli/src/tx.rs`) with `--dry-run`, `--json`, and `--submit-cmd` / `WLEZ_SUBMIT_CMD` hook
- **`e2e/` (`wlez-e2e`) & `tools/`:**
  - `e2e/tests/wlez.rs`: full compiled RISC-V guest integration tests on `lee::V03State` (behind `--features guests`)
  - `e2e/src/bin/wlez-local-chain.rs`: in-process standalone LEZ v0.4.1 sequencer binary (behind `--features chain`)
  - `e2e/wlez-e2e.sh`: standalone sequencer end-to-end shell script modelled on `reference/names-core/wallet-e2e.sh`
  - `tools/lez-test-key.sh`: run-time fetcher for LEZ v0.4.1's published local-test genesis key (`PRIVATE_KEY_PUB_ACC_A`); zero keys are hard-coded anywhere in the repository
- **`README.md`:** overview, CLI usage, LEZ v0.4.1 testnet deploy runbook listing all fixed-forever parameters, and known limits.

## 2. Tests written and what each checks

### `core/src/lib.rs` (8 unit tests)
- `all_four_pdas_are_distinct_and_program_scoped`: all four PDAs are pairwise distinct, nonzero, distinct from `program`, and change per deployment.
- `state_borsh_round_trips_and_empty_is_none`: `WlezState::decode(&[]) == None`; `Settings` and `Vault` round-trip through Borsh.
- `instructions_and_internal_messages_round_trip`: every `Instruction` and `Internal` variant round-trips through Borsh.
- `validate_create_token_enforces_token_program_and_name_bounds`: accepts valid token program and 1..=64-byte names; rejects zero/native/self token program and 0- or 65-byte names.
- `validate_wrap_refuses_zero_and_reserved_accounts`: refuses `amount == 0`, `from == vault_pda`, `to_holding == burn_holding_pda`, `to_holding == definition_pda`.
- `validate_unwrap_refuses_zero_and_reserved_accounts`: refuses `amount == 0`, `from_holding == burn_holding_pda`, `from_holding == definition_pda`, `to == vault_pda`.
- `backing_invariant_checks_equality`: `check_backing_invariant` passes on equality and fails on any mismatch.
- `event_selectors_are_distinct_and_deterministic`: verifies the 8-byte SHA-256 selectors for `TokenCreated`, `Wrapped`, `Unwrapped`.

### `program/src/lib.rs` (9 multi-program `WholeExecution` tests)
Runs the real `lee_core::execution_state::WholeExecution` engine with the real `wlez_program::handle`, `token_program::handle_message`, and `lee_core::native_token::handle_message`, asserting zero leaked async mailbox messages and `vault native LEZ == wLEZ total_supply` after every step:
- `create_token_is_write_once_and_header_only`: non-header caller refused; header call succeeds; second `CreateToken` refused.
- `two_users_wrap_and_unwrap_in_turns_preserving_invariant_after_every_step`: Alice & Bob wrap and unwrap in turns, unwrap to a third recipient (Charlie), wrap into a separate holding account, unwind all the way back to `0`, and re-wrap from `0` (verifying `vault_pda` stays admitted).
- `refuses_over_unwrap_and_keeps_state_unchanged`: unwrapping `balance + 1` panics `"insufficient balance"`; balances, supply, and invariant unchanged.
- `refuses_unwrap_of_another_persons_wlez`: Bob trying to unwrap Alice's holding without Alice's signature is refused; state and invariant unchanged.
- `refuses_wrap_zero_and_unwrap_zero`: both `Wrap(0)` and `Unwrap(0)` are refused cleanly.
- `refuses_wrap_with_insufficient_native_lez`: native `TransferError::InsufficientBalance` aborts the whole transaction; zero wLEZ minted.
- `refuses_unwrap_using_a_different_token_holding`: creates a separate `JEF` token on the same token program; attempting to unwrap `JEF` as `wLEZ` panics `"recipient holds another token"` at `burn_holding_pda`; zero `JEF` debited and zero native LEZ released.
- `refuses_unwrap_to_vault_and_wrap_with_missing_vault_declaration`: `Unwrap` with `to == vault_pda` is refused; `Wrap` omitting `(vault_pda, NATIVE)` from `public_context` fails with `ExecutionError::UndeclaredActor` (proving native `Credit` cannot be left unpromoted in the mailbox).
- `unsolicited_donations_do_not_dos_wrap_or_unwrap`: direct native LEZ donation to `vault_pda` and direct wLEZ donation to `burn_holding_pda` do not break or DoS subsequent wraps/unwraps.

### `cli/src/` (3 unit tests)
- `cli/src/main.rs`: `parses_base58_prefixed_and_hex_account_ids` (`base58`, `Public/<base58>`, 64-char hex, and invalid input refusal).
- `cli/src/rpc.rs`: `decodes_actor_state_from_byte_array_and_base64` (verifies `getAccountView` decoding for both JSON byte arrays and base64 strings).
- `cli/src/tx.rs`: `plans_round_trip_borsh_instruction_and_reject_invalid_inputs` (verifies exact declared actor counts, Borsh round-trip for `create-token`/`wrap`/`unwrap`, and refusal of `wrap 0` and `unwrap --to <vault_pda>`).

### `e2e/tests/wlez.rs` (2 full compiled RISC-V guest suites on `lee::V03State`)
- `two_users_wrap_and_unwrap_in_turns_with_invariant_after_every_step`: exercises `CreateToken`, Alice & Bob wrapping/unwrapping in turns, unwrap to Charlie, and unwinding to `0` using real `WLEZ_GUEST_ELF` and `TOKEN_GUEST_ELF`.
- `refuses_over_unwrap_other_users_wlez_wrap_zero_and_foreign_token`: exercises over-unwrap, unauthorized unwrap of another user's wLEZ, `Wrap(0)` / `Unwrap(0)`, foreign-token (`JEF`) unwrap attack, unwrap to `vault_pda`, and native vault donation resilience with real ELFs.

### `e2e/wlez-e2e.sh` (standalone LEZ v0.4.1 sequencer script)
- Boots a fresh standalone sequencer, fetches LEZ's local-test key at run time, deploys `token_guest` and `wlez_guest` via `program-loader deploy`, runs `create-token`, Alice & Bob turns of `wrap`/`unwrap`, checks `wlez status --json` (exact supply, vault balance, `invariant_ok == true`, `mint_authority == definition_pda`) after every step, and verifies refusals for over-unwrap, `wrap 0`, unauthorized unwrap of Alice's holding, and repeat `create-token`.

## 3. How `Unwrap` stays atomic

1. `Unwrap` never sends `Burn` directly to the caller-supplied `from_holding` (because `token::burn` does not check `definition_id`).
2. Instead, `(settings_pda, wlez)` emits three `SyncMessage`s in depth-first LIFO order:
   - `TokenMessage::Transfer { to: burn_holding_pda, amount }` on `(from_holding, token_program)` using the lent grant from `from_holding`'s signature.
   - `TokenMessage::Burn { amount }` on `(burn_holding_pda, token_program)` authorized by `burn_holding_seed()`.
   - `native_token::custody_transfer(vault_pda, vault_seed(), to, amount)` on `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)`.
3. Because Step 2 sends a `SyncMessage` to the public PDA `(burn_holding_pda, token_program)`, that actor **must** be declared in `public_context.actors` (otherwise `ExecutionError::UndeclaredActor`), which unconditionally promotes Step 1's async `Internal::IncreaseBalance` onto `work_stack` before Step 2 begins. `increase_balance` verifies `holding.definition_id == definition_pda` (rejecting any non-wLEZ token).
4. Step 2's `Burn` synchronously sends `Internal::DecreaseSupply` to `definition_pda` before Step 3 runs.
5. Step 3 debits `vault_pda` by `amount` (and guards `to != vault_pda`). Any panic or execution error in any step aborts `Executor::run` and rolls back the entire transaction; LEZ is never released unless an equal amount of genuine wLEZ is burned in the same transaction.

## 4. Fixed-forever parameters

Once deployed with `--immutable` and initialized with `CreateToken`:
- wLEZ program account ID and bytecode (`ProgramHeader.image_id`, `immutable: true`)
- Pinned `token_program` ID (write-once in `settings_pda`)
- All four PDA addresses (`settings_pda`, `vault_pda`, `definition_pda`, `burn_holding_pda`)
- Token `name` (e.g. `"wLEZ"`, in both `TokenDefinition` and `Settings`)
- `mint_authority = Some(definition_pda)` (no `SetAuthority` instruction exists in `wlez`)
- 1:1 conversion rate in base units, zero fees, and zero admin privileges

## 5. What still needs the build machine (and items to verify)

Because compilation was not permitted in this session, the following still need to be run on the build machine:

1. **Host compile & unit tests:**
   ```bash
   cargo test -p wlez-core -p wlez-program -p wlez-cli
   ```
2. **RISC-V guest build & `lee::V03State` full-guest integration tests:**
   ```bash
   RISC0_DEV_MODE=1 cargo test -p wlez-e2e --features guests
   ```
3. **Standalone local-chain e2e (`e2e/wlez-e2e.sh`):**
   - Build `wlez` CLI (`cargo build --release -p wlez-cli`), guest ELFs (`cargo build --release -p wlez-methods`), and `sequencer_service --features standalone` at LEZ `v0.4.1` (or `wlez-local-chain` via `--features chain`).
   - Run `bash e2e/wlez-e2e.sh` (and `chmod +x e2e/wlez-e2e.sh tools/lez-test-key.sh` if desired).
4. **Items I wasn't 100% sure of (not in `reference/`):**
   - **Direct LEZ wallet crate transaction submission in `cli/`:** `reference/` did not include the source of `logos-execution-zone`'s `wallet` crate (`wallet_core` / `sequencer_client`) or `reference/vest/sdk/`, so I did not guess its Rust method signatures. Instead, `wlez status` queries LEZ JSON-RPC (`getAccountView`) directly, and `create-token`/`wrap`/`unwrap` emit a verified `TxPlan` JSON with a `--submit-cmd` / `WLEZ_SUBMIT_CMD` seam. Wiring direct wallet submission on the build machine only needs replacing/wrapping `emit_plan_or_submit` in `cli/src/main.rs` with the v0.4.1 `wallet` crate call.
   - **`tools/lez-test-key.sh` path inside `logos-execution-zone` v0.4.1:** `reference/names-core/wallet-e2e.sh:60` cites `PRIVATE_KEY_PUB_ACC_A in lez/testnet_initial_state`, without the exact filename inside that crate. `tools/lez-test-key.sh` searches all `*.rs` files under `$LEZ_REPO/lez/testnet_initial_state` and falls back to `src/lib.rs` / `src/main.rs` on GitHub raw — verify the exact file path against a v0.4.1 checkout if running without `LEZ_REPO`.
   - **RISC Zero guest target compilation of `wlez-core` / `wlez-program`:** `wlez-core/Cargo.toml` follows `reference/vest/program/Cargo.toml` (`risc0-zkvm = { version = "3.1.0", default-features = false, features = ["std"] }`, `lee_core` without `host` feature). Verify `cargo build -p wlez-methods` builds cleanly with the build machine's `rzup` toolchain (`rust-toolchain.toml` is pinned to `1.98.1`, matching `reference/vest/rust-toolchain.toml`).
   - **`e2e/Cargo.toml` optional `wlez-methods` + `lee`:** Verify `cargo test --workspace` (without `--features guests`) doesn't trigger `methods/build.rs` when `rzup` is absent; if it does, run `cargo test -p wlez-core -p wlez-program -p wlez-cli` without `rzup` and `cargo test --workspace` with `rzup`.
   - **Executable file bits:** `chmod` was not in the allowed commands list, so `e2e/wlez-e2e.sh` and `tools/lez-test-key.sh` are committed with mode `0644` (run via `bash e2e/wlez-e2e.sh` or `chmod +x` on the build host).

## 6. Known limits

- Logos's token program stores at most one token holding per account ID; users who hold another token (such as JEF) on their primary account should wrap into a separate holding account (`--holding <id> --init-holding`) or ATA.
- Unwrapping native LEZ directly into a brand-new, unadmitted public `to` account requires admitting `to` first (standard LEZ v0.4.1 public account admission rule).
- Unsolicited direct native LEZ transfers to `vault_pda` remain permanently in the vault as excess backing (`vault_lez > total_supply`), and unsolicited direct wLEZ transfers to `burn_holding_pda` remain stranded in `burn_holding_pda`; neither can be stolen or used to DoS `Wrap`/`Unwrap`.
- Trustless immutability requires deploying the program header with `--immutable` in the program loader.
