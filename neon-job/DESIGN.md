# wLEZ (Wrapped LEZ) Design Review for LEZ v0.4.1

**Verdict:** Atomic 1:1 `Wrap` and `Unwrap` are **fully achievable** in LEZ v0.4.1's actor model without relying on a prior burn or transfer. Both operations settle within a single transaction, and the backing invariant (`vault native LEZ == wLEZ total_supply`) holds after every committed transaction.

---

## 1. How `Wrap` takes the caller's LEZ and mints in one transaction

### Execution & authority primitives
- A transaction's root call receives grants for every public actor whose account signed the transaction and was declared `Authority::Signer` (`reference/lee-core/src/execution_state.rs:1125-1157`, `Executor::root_grants`).
- A handler may forward any grant it holds onto an outgoing `SyncMessage` via `.with_grants(...)` or `.with_lent_grant(input)` (`reference/lee-core/src/program/mod.rs:371-381`; checked in `reference/lee-core/src/execution_state.rs:1318-1337`).
- A handler may authorize a public PDA derived from its own `program_account_id` and a `PdaSeed` via `.with_pda_seeds([seed])` (`reference/lee-core/src/program/mod.rs:199-214, 365-368`; checked in `reference/lee-core/src/execution_state.rs:1564-1597`).
- Outgoing `SyncMessage`s are pushed onto a LIFO `work_stack` in reverse order (`reference/lee-core/src/execution_state.rs:429-431, 1530-1531`), so they run **depth-first in emission order**: each message and its entire subtree complete before the next sibling starts.
- Any `AsyncMessage` whose destination `to` is declared in `public_context.actors` (`self.public_context.runs_publicly(to)`) is **automatically promoted** to run synchronously inside the same transaction rather than being queued to the async mailbox (`reference/lee-core/src/execution_state.rs:1503-1529`).

### Actor-by-actor `Wrap` flow
The caller submits a root call `Instruction::Wrap { from, to_holding, amount }` directly to `(settings_pda, wlez_program)` (the same direct-to-PDA root pattern used by AMM pools in `reference/lez-programs/programs/amm/src/lib.rs:72-77`, avoiding an extra actor hop). The transaction signs `from` for `(from, NATIVE_TOKEN_PROGRAM_ID)` (and `to_holding` for `(to_holding, token_program)` if `to_holding` is uninitialized and needs auto-initialization), and declares:
- `(settings_pda, wlez_program)` (root)
- `(from, NATIVE_TOKEN_PROGRAM_ID)` (`Signer`)
- `(to_holding, token_program)` (`Signer` if initializing, otherwise `None`)
- `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)` (`None`)
- `(definition_pda, token_program)` (`None`)

`(settings_pda, wlez_program)` loads its immutable `Settings { token_program, definition, name }`, checks `amount > 0`, `from != vault_pda`, `to_holding != burn_holding_pda`, `to_holding != definition`, and `input.grants.contains(&Actor::native_balance(from))`, emits `wlez::Wrapped`, and sends up to 5 `SyncMessage`s in order:

1. **(Optional, when `input.grants` contains `(to_holding, token_program)`):**
   `(settings_pda, wlez_program)` $\xrightarrow{\text{sync, lent grant}}$ `(to_holding, token_program)`:
   `token_core::Message::InitializeHolding { definition: definition_pda }`.
   - Same auto-init pattern as `reference/lez-programs/programs/token_mint_authority/src/faucet_mint.rs:99-105`.
   - If empty, the holding lends its grant to `(definition_pda, token_program)` via `Internal::RequestHolding`, which hands the grant back in `Internal::InitHolding { amount: 0 }` (`reference/lez-programs/programs/token/src/initialize_holding.rs:17-77`).
   - If already a wLEZ holding, this is a no-op (`initialize_holding.rs:29-31`). If it holds another token or is a definition, it panics (`initialize_holding.rs:32-34`).

2. **Take native LEZ into the vault:**
   `(settings_pda, wlez_program)` $\xrightarrow{\text{sync, lent grant}}$ `(from, NATIVE_TOKEN_PROGRAM_ID)`:
   `native_token::Message::Transfer { to: vault_pda, amount }` (same lent-grant debit pattern as `reference/names-core/lib.rs:1604-1610` and `reference/vest/program/src/lib.rs:393-402`).
   - `native_token::handle_message` (`reference/lee-core/src/native_token.rs:68-70, 92-101`) verifies `input.is_authorized()`, subtracts `amount` from `from`, and emits `AsyncMessage` `native_token::Message::Credit(amount)` to `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)`.
   - Because Step 4 sends a `SyncMessage` to `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)` and `vault_pda` is a public PDA (can never be private; see `reference/lee-core/src/program/mod.rs:202, 264`), `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)` **must** be declared in `public_context.actors` (otherwise Step 4 fails with `ExecutionError::UndeclaredActor`, `execution_state.rs:1232-1239, 1308-1314`).
   - Therefore `Credit(amount)` is **unconditionally promoted** (`execution_state.rs:1509-1525`) and runs immediately (`native_token.rs:71-79`), increasing `vault_pda`'s native balance by `amount` before Step 3 begins.
   - `vault_pda` is already admitted in public state (written with a `WlezState::Vault` marker during `CreateToken`), so `Credit(amount)` never fails admission even when vault balance starts at `0` (compare `reference/lee-core/src/execution_state.rs:1242-1262` and `reference/lee-core/src/execution_state/tests.rs:4033-4067`).

3. **Mint wLEZ 1:1:**
   `(settings_pda, wlez_program)` $\xrightarrow{\text{sync, pda\_seeds=[definition\_seed]}}$ `(definition_pda, token_program)`:
   `token_core::Message::Mint { definition: definition_pda, to: to_holding, amount }`.
   - Because `definition_pda` is its own `mint_authority` (as in `reference/lez-programs/programs/amm/src/new_definition.rs:138-144` and `reference/lez-programs/programs/stablecoin/src/initialize.rs:59-66`), `token::mint` takes the direct self-authority branch (`reference/lez-programs/programs/token/src/mint.rs:22-29`) without an extra authority-actor hop.
   - `raise_supply` (`mint.rs:47-74`) adds `amount` to `definition.total_supply`, emits `Minted`, and emits `AsyncMessage` `Internal::IncreaseBalance { definition: definition_pda, amount }` to `(to_holding, token_program)`.
   - Because Step 5 sends a `SyncMessage` to `(to_holding, token_program)`, any public `to_holding` must be declared in `public_context.actors`, so `IncreaseBalance` is **automatically promoted** and credits `to_holding` immediately (`reference/lez-programs/programs/token/src/transfer.rs:37-71`), failing the transaction if `to_holding` is uninitialized or holds another token.

4. **Force promotion & verify vault settlement:**
   `(settings_pda, wlez_program)` $\xrightarrow{\text{sync}}$ `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)`: `native_token::Message::ReadState`.
   - `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)` replies `StateReply` (`native_token.rs:80-87`) to `(settings_pda, wlez_program)`.
   - `(settings_pda, wlez_program)` verifies `input.from == Some(Actor::native_balance(vault_pda))` and `native_token::decode_balance(&reply.state)` succeeds with a nonzero balance (since `amount > 0` just landed).
   - **Why this matters:** without a `SyncMessage` targeting `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)`, a caller could omit `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)` from `public_context`, leaving `Credit(amount)` unpromoted in the async mailbox while `total_supply` already increased — breaking `vault LEZ == total_supply` until someone claimed the mailbox entry. Step 4 makes that impossible.

5. **Force promotion & verify destination holding:**
   `(settings_pda, wlez_program)` $\xrightarrow{\text{sync}}$ `(to_holding, token_program)`: `token_core::Message::ReadState`.
   - `(to_holding, token_program)` replies `StateReply` (`reference/lez-programs/programs/token/src/read_state.rs:6-9`) to `(settings_pda, wlez_program)`.
   - `(settings_pda, wlez_program)` verifies `TokenState::decode(&reply.state)` is `Some(TokenState::Holding(h))` with `h.definition_id == settings.definition`.
   - Forces promotion of `IncreaseBalance` for all public holdings and prevents minting into an uninitialized or wrong-token holding (which would otherwise strand `IncreaseBalance` unclaimably in a mailbox).

---

## 2. How `Unwrap` makes burn-then-release atomic (async messages & mailboxes)

**Unwrap IS atomic** in LEZ v0.4.1, using the **transfer-to-PDA-then-burn** pattern from `reference/lez-programs/programs/stablecoin/src/repay_debt.rs:22-27, 208-227`.

### Why a direct `Burn` on the caller's holding is unsafe
In `reference/lez-programs/programs/token/src/burn.rs:15-27`, `Message::Burn { amount }` debits whatever `TokenHolding` is at `input.receiver` and forwards `Internal::DecreaseSupply` to `holding.definition_id` — it **does not check** which token definition the holding belongs to. If `wlez` forwarded `Burn` straight to a caller-supplied `from_holding`, an attacker could pass a holding of any other token on `token_program`, burn that token, and drain native LEZ from `vault_pda` (the exact hazard explained in `stablecoin/src/repay_debt.rs:22-27`).

### Actor-by-actor `Unwrap` flow
The caller submits a root call `Instruction::Unwrap { from_holding, to, amount }` to `(settings_pda, wlez_program)`, signing `from_holding` with `Authority::Signer` on `(from_holding, token_program)` and declaring:
- `(settings_pda, wlez_program)` (root)
- `(from_holding, token_program)` (`Signer`)
- `(burn_holding_pda, token_program)` (`None`)
- `(definition_pda, token_program)` (`None`)
- `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)` (`None`)
- `(to, NATIVE_TOKEN_PROGRAM_ID)` (`None`, for immediate public payout)

`(settings_pda, wlez_program)` checks `amount > 0`, `from_holding != burn_holding_pda`, `from_holding != settings.definition`, `to != vault_pda` (preventing self-crediting the vault while burning wLEZ — the exact guard in `reference/lez-programs/programs/stablecoin/src/withdraw_collateral.rs:6-7, 174-184`), and `input.grants.contains(&Actor::new(from_holding, settings.token_program))`. It emits `wlez::Unwrapped` and sends 3 `SyncMessage`s in order:

1. **Pull genuine wLEZ into `burn_holding_pda`:**
   `(settings_pda, wlez_program)` $\xrightarrow{\text{sync, lent grant}}$ `(from_holding, token_program)`:
   `token_core::Message::Transfer { to: burn_holding_pda, amount }`.
   - `token::transfer` (`token/src/transfer.rs:17-32`) verifies `from_holding` authorized the debit and holds `>= amount`, debits `from_holding`, and emits `AsyncMessage` `Internal::IncreaseBalance { definition: holding.definition_id, amount }` to `(burn_holding_pda, token_program)`.
   - **Why `IncreaseBalance` cannot stay in the mailbox:** Step 2 immediately sends a `SyncMessage` to `(burn_holding_pda, token_program)`. Because `burn_holding_pda` is a public PDA initialized during `CreateToken`, `(burn_holding_pda, token_program)` **must** be declared in `public_context.actors` or Step 2 fails with `ExecutionError::UndeclaredActor` (`execution_state.rs:1232-1239, 1308-1314`).
   - Therefore `self.public_context.runs_publicly((burn_holding_pda, token_program))` is unconditionally `true`, and `execution_state.rs:1509-1525` **promotes `IncreaseBalance` onto `work_stack` immediately** so it executes before Step 2 starts.
   - `token::increase_balance` (`token/src/transfer.rs:48-51`) enforces `holding.definition_id == definition` (`"recipient holds another token"`). Because `burn_holding_pda` was initialized as a holding of `definition_pda` during `CreateToken`, **any non-wLEZ holding panics here and aborts the transaction**.

2. **Burn `amount` wLEZ synchronously from `burn_holding_pda`:**
   `(settings_pda, wlez_program)` $\xrightarrow{\text{sync, pda\_seeds=[burn\_holding\_seed]}}$ `(burn_holding_pda, token_program)`:
   `token_core::Message::Burn { amount }`.
   - `token::burn` (`token/src/burn.rs:15-27`) checks `is_authorized()` (via `burn_holding_seed`), debits `burn_holding_pda` by `amount`, and sends **`SyncMessage`** `Internal::DecreaseSupply { amount }` to `(definition_pda, token_program)`.
   - `token::decrease_supply` (`token/src/burn.rs:30-42`) synchronously decrements `definition.total_supply` by `amount` and emits `Burned`. There is **no async message** in `Burn`.
   - Because `work_stack` runs depth-first (`execution_state.rs:429-431, 1530-1531`), the entire transfer + credit + burn + `DecreaseSupply` chain completes **before Step 3 runs**.

3. **Release `amount` native LEZ from `vault_pda` to `to`:**
   `(settings_pda, wlez_program)` $\xrightarrow{\text{sync, pda\_seeds=[vault\_seed]}}$ `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)`:
   `native_token::custody_transfer(vault_pda, vault_seed(), to, amount)` (`reference/lee-core/src/native_token.rs:105-116`, same pattern as `reference/names-core/lib.rs:1752-1757` and `reference/vest/program/src/lib.rs:731`).
   - `native_token::handle_message` (`native_token.rs:68-70, 92-101`) verifies the PDA seed grant, synchronously debits `vault_pda` by `amount`, and emits `AsyncMessage` `native_token::Message::Credit(amount)` to `(to, NATIVE_TOKEN_PROGRAM_ID)`.
   - When `(to, NATIVE_TOKEN_PROGRAM_ID)` is declared in `public_context`, `Credit(amount)` is promoted and lands on `to` in the same transaction. Even if `to` is private or undeclared (so `Credit` sits in the mailbox for `to` to claim), `vault_pda` is already debited by `amount` and `total_supply` is already reduced by `amount`, so `vault LEZ == wLEZ total_supply` still holds immediately.

### Why it is atomic and donation-safe
- Every step runs inside a single `Executor::run` loop (`reference/lee-core/src/execution_state.rs:1202-1216`). Any panic or error aborts the loop before `mode.finish(self)` commits staged state changes.
- **Unsolicited donations do not break or DoS `Unwrap`:**
  - Donating wLEZ directly to `burn_holding_pda` only leaves extra wLEZ sitting in `burn_holding_pda` (still counted in `total_supply` and backed by `vault_pda`); `Unwrap` always pulls `amount` from `from_holding` first before burning `amount`, so no one can drain donated wLEZ or extract extra LEZ.
  - Donating native LEZ directly to `vault_pda` cannot be prevented at the protocol level (`native_token.rs:71-79`), so `wlez` does **not** assert strict `vault == total_supply` on-chain (which would let a 1-unit donation brick the contract); instead, every normal wrap/unwrap preserves `vault == total_supply` exactly, and any unsolicited LEZ donation strictly increases `vault > total_supply` (over-collateralized, never under-collateralized).

---

## 3. Accounts, PDAs, and fixed-forever parameters

All PDAs are public PDAs derived from the deployed wLEZ program account ID `P` via `AccountId::for_public_pda(&P, &seed)` (`reference/lee-core/src/program/mod.rs:199-214`), where each seed is `PdaSeed::new(sha256(domain))`. Each PDA has a single role so a PDA seed grant sent to `token_program` can never authorize `vault_pda` or `settings_pda` (heeding `reference/lez-programs/programs/token_mint_authority/core/src/lib.rs:4-5`).

| Account / PDA | Seed domain | Actor state(s) | Purpose |
|---|---|---|---|
| **Program header `P`** | Deployed account | `(P, PROGRAM_LOADER_ACCOUNT_ID)` (`ProgramHeader`, `program/mod.rs:582-590`); `(P, token_program)` (`TokenHolding { balance: 0 }`) | Program identity; signs the one-time `CreateToken` call and serves as the empty `0`-balance initial holding required by `NewDefinition` (`stablecoin/src/initialize.rs:16-18, 59-64`). Zero special privileges after `CreateToken`. |
| **`settings_pda`** | `b"/wlez/v1/settings"` | `(settings_pda, P)` -> `WlezState::Settings(Settings)` | Stores `{ version: 1, token_program, definition, name }`. Root target for `Wrap` and `Unwrap`. Never mutates after `CreateToken`. |
| **`vault_pda`** | `b"/wlez/v1/vault"` | `(vault_pda, NATIVE_TOKEN_PROGRAM_ID)` -> native LEZ balance; `(vault_pda, P)` -> `WlezState::Vault` | Holds locked native LEZ backing wLEZ 1:1. `WlezState::Vault` is written once in `CreateToken` so `vault_pda` stays admitted in public state even at balance `0`. |
| **`definition_pda`** | `b"/wlez/v1/definition"` | `(definition_pda, token_program)` -> `TokenState::Definition(TokenDefinition)` | The wLEZ token definition on Logos's token program, with initial `total_supply = 0` and `authority = Some(definition_pda)`. |
| **`burn_holding_pda`** | `b"/wlez/v1/burn_holding"` | `(burn_holding_pda, token_program)` -> `TokenState::Holding(TokenHolding)` | Program-owned wLEZ holding (initialized to `0` in `CreateToken`) used as the authenticated transfer-then-burn sink in `Unwrap`. |

### One-time initialization (`CreateToken`)
Sent as a signed root call to `(P, P)` by the program header key (mirroring `reference/lez-programs/programs/stablecoin/src/initialize.rs:44-80` and `reference/vest/program/src/lib.rs:491-501`) with `P` declared `Signer` on both `(P, P)` and `(P, token_program)`. Requiring `(P, P)` prevents a stranger from front-running initialization with a fake `token_program` or garbage name immediately after deploy. `CreateToken` atomically sends:
1. `Internal::InitSettings` to `(settings_pda, P)` (`[settings_seed]`) — asserts `pre_state.is_empty()` and writes `Settings`.
2. `Internal::InitVault` to `(vault_pda, P)` (`[vault_seed]`) — asserts `pre_state.is_empty()` and writes `WlezState::Vault`.
3. `TokenMessage::NewDefinition { name, total_supply: 0, mint_authority: Some(definition_pda), holding: P }` to `(definition_pda, token_program)` (`[definition_seed]`, lent grant `(P, token_program)`).
4. `TokenMessage::InitializeHolding { definition: definition_pda }` to `(burn_holding_pda, token_program)` (`[burn_holding_seed]`).

### Fixed forever once created
1. **wLEZ program ID `P` and bytecode (`ProgramHeader.image_id`):** Fixed forever once the program header is marked `immutable: true` in the program loader (`program/mod.rs:588-590`).
2. **Pinned `token_program` ID:** Written once into `settings_pda`; no instruction exists to update `settings_pda`.
3. **wLEZ `definition_pda`, `vault_pda`, `burn_holding_pda`, `settings_pda` addresses:** Deterministically derived from `P` and constant seed domains.
4. **Token `name` (e.g. `"wLEZ"`):** Stored in `TokenDefinition` and `Settings`. Logos's token program has no rename message (`reference/lez-programs/programs/token/core/src/lib.rs:62-106`), and `settings_pda` is write-once.
5. **`mint_authority = Some(definition_pda)`:** `wlez` has no instruction that ever sends `token_core::Message::SetAuthority` (`token/core/src/lib.rs:99-102`). Only `wlez`'s `Wrap` path ever passes `definition_seed` to `token_program`.
6. **1:1 conversion rate and zero admin privileges:** No admin account is stored in `Settings`; nobody can mint without depositing native LEZ, move `vault_pda` without burning wLEZ, pause wrapping/unwrapping, or rotate any authority.

---

## 4. Failure & edge-case behavior

| Scenario | Where it fails | Result |
|---|---|---|
| **Unwrap more than you hold** (`amount > holding.balance`) | `token::transfer` (`reference/lez-programs/programs/token/src/transfer.rs:23-26`): `checked_sub(amount).expect("insufficient balance")` | Guest panics before `IncreaseBalance`, `Burn`, or `custody_transfer` runs. Entire transaction reverts (`execution_state.rs:1207-1216`); balances, supply, and vault are unchanged. |
| **Unwrap someone else's wLEZ** (caller does not sign `from_holding`) | Early check at `(settings_pda, wlez)`: `assert!(input.grants.contains(&holding_actor), "wlez: holding owner must authorize unwrap")`. Defense in depth: `.with_lent_grant(input)` (`program/mod.rs:378-381`) attaches no grant and `token::transfer` (`token/src/transfer.rs:18-21`) panics `"sender holding must authorize the transfer"`. | Transaction reverts immediately; no wLEZ moved or burned, no LEZ released. |
| **Unwrap a holding of a different token** (e.g. JEF instead of wLEZ) | Promoted `token::increase_balance` on `burn_holding_pda` (`token/src/transfer.rs:48-51`): `assert!(holding.definition_id == definition, "recipient holds another token")`. | Transaction reverts before `Burn` or `custody_transfer`; no JEF debited, no wLEZ burned, no LEZ released. |
| **Wrap 0** (or **Unwrap 0**) | Entry check at `(settings_pda, wlez)`: `assert!(amount > 0, "wlez: wrap amount must be nonzero")` (and `"wlez: unwrap amount must be nonzero"`). | Refused cleanly before any external message or event is emitted. |
| **Unwrap with `to == vault_pda`** (or **Wrap with `from == vault_pda`** / **`to_holding == burn_holding_pda`**) | Entry check at `(settings_pda, wlez)`: `assert_ne!(to, vault_pda, ...)` (mirroring `stablecoin/src/withdraw_collateral.rs:175-184`). | Refused cleanly so a burn can never pay the vault back and break `vault == total_supply`. |
| **Any reverted step** (insufficient native LEZ on `Wrap`, uninitialized unsigned `to_holding`, `to_holding` holding another token, missing declared actor like `vault_pda` or `burn_holding_pda`, unadmitted public recipient `to`) | `run_actor_with` panics before `Transition::commit` (`program/mod.rs:766-784`) or `Executor` returns `Err(...)` (`execution_state.rs:1207-1216, 1444`). | All staged transitions live in `Executor.accounts` (`execution_state.rs:425, 1458-1463`) and are discarded on error. Zero state changes commit; `vault LEZ == wLEZ total_supply` is preserved unconditionally. |
