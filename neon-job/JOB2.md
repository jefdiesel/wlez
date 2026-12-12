# Job 2: wLEZ CLI that really sends, and a testnet deploy script

Work only inside `~/logos/neon-mac/lez-wrap`. Read `neon-job/REPORT.md` (your job 1 report) first.

## Where things stand

Built and tested on the build machine (2026-12-12):
- Host tests: 20 pass (`wlez-core` 8, `wlez-program` 9, `wlez-cli` 3).
- Full compiled-guest suites (`RISC0_DEV_MODE=1 cargo test -p wlez-e2e --features guests`): both pass.
- Fixes made there (already committed, keep them): `use crate::event::WlezEvent as _;` in the
  selector test; clap `env` feature in `cli/Cargo.toml`; in `e2e/tests/wlez.rs` the account is kept
  in a local before `.data.actor_state(..)`, and the program header is no longer re-added as a plain
  account (that replaced the program: `UnknownProgram`).
- The vendored token program matches Logos's `lez-programs` at 1a549ea line for line.

What's missing: the `wlez` CLI only prints a TxPlan and relies on `WLEZ_SUBMIT_CMD`. Nobody can
use wLEZ until it signs and sends itself.

## Do

1. **Real sending in `cli/`.** Sign and send with the user's LEZ v0.4.1 wallet, the way Vest's CLI
   does: read `reference/vest-sdk/src/lez.rs` (the `WalletCore` client: open with password from the
   env var, zone-bound signing, `verify_zone`, dry run, gas limit, waiting for the block, `last_tx`)
   and `reference/vest/cli/src-latest/`. Commands: `create-token`, `wrap`, `unwrap`, `status`.
   Every write: `--dry-run` shows exactly what will be signed (accounts, amounts, fee estimate) and
   sends nothing; `--yes` sends, waits for the block, prints the tx hash and the new balances.
   Flags: `--network testnet|local` (profile file), `--wallet-home <dir>`, `--rpc` override.
   Remove `WLEZ_SUBMIT_CMD` / `--submit-cmd`.
2. **Network profile** `networks/lez-testnet.json` (copy the shape of `reference/vest/networks/
   lez-testnet.json`): sequencer URL, zone id, Logos token program
   `FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y`, and an empty `wlez_program` filled in after
   deploy. The CLI reads program ids from the profile, never hard-coded.
3. **Deploy script** `deploy/deploy-testnet.sh` modelled on `reference/vest/deploy/deploy.sh`:
   checks the guest image id against `deploy/expected-image-ids.txt`, deploys the wLEZ guest, then
   runs `CreateToken`. Two settings are fixed forever and have **no default**: `IMMUTABLE=0|1` and
   `TOKEN_NAME=...`; the script refuses to run without both, prints them back, and asks for a typed
   `yes` before broadcasting. Dry run by default.
4. **`e2e/wlez-e2e.sh`** uses the CLI directly (no submit command): create token, two users wrap and
   unwrap in turns, invariant (vault LEZ == wLEZ supply) checked after every step, refusals checked.
5. Tests for argument parsing, profile loading, and dry run touching nothing.
6. Update `README.md` and append a "Job 2" section to `neon-job/REPORT.md`: what changed, how to
   run, items to verify on the build machine, known limits.

## Rules

Same as job 1: no cargo/nix builds here; only the allowed commands; read the real code before
using a signature; write what you're unsure of in the report instead of guessing; never write or
print keys, seeds or passwords; commit in small steps; don't push.
