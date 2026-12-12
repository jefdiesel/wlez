# Job: wrapped LEZ (wLEZ) for the LEZ v0.4.1 testnet: design review, then build

Work only inside this folder (`~/logos/neon-mac/lez-wrap`). Every path below is relative to it.

## Why

Logos's AMM (in `reference/lez-programs/programs/amm`) pairs two tokens of Logos's token program
(`reference/lez-programs/programs/token`). Native LEZ is the chain's built-in balance, moved by a
different built-in program (`native_token` in `reference/lee-core/src/native_token.rs`), so a pool
can't hold it. wLEZ is a token of Logos's token program backed 1:1 by native LEZ held by our
program, like WETH on Ethereum. Then a JEF/wLEZ pool works on Logos's AMM unchanged.

## What it does

- **Wrap(amount):** `amount` native LEZ moves from the caller into a vault the program controls,
  and the program mints exactly `amount` wLEZ (1:1 in base units) into the caller's wLEZ holding.
- **Unwrap(amount, to):** `amount` wLEZ is burned from the caller's holding, and exactly `amount`
  native LEZ goes from the vault to `to` (default: the caller). LEZ is never released unless that
  burn happens in the same transaction. Don't rely on an earlier, separate burn or transfer.
- **Invariant:** vault LEZ == wLEZ `total_supply`, always.
- The wLEZ token is created on Logos's token program with `total_supply` 0 and
  `mint_authority` = the program's own actor/PDA, so only the program mints. No admin can mint,
  move the vault, or change the authority.

## Phase 1: design review (write `neon-job/DESIGN.md` first)

Read the real code, not docs from memory:
- `reference/lez-programs/programs/token/core/src/lib.rs`: `NewDefinition` with `mint_authority`,
  `Mint` routed through the authority's actor, `Burn`, the `Internal` messages.
- `reference/lez-programs/programs/token_mint_authority`: a program acting as a token's mint
  authority (closest to Wrap's mint).
- `reference/lez-programs/programs/stablecoin`: locks collateral and mints/burns a token, probably
  the closest whole pattern (look at how it releases collateral on burn).
- `reference/lez-programs/programs/amm`: how a program chains token calls.
- `reference/lee-core/src/native_token.rs` and `reference/lee-core/src/program*`: native LEZ
  transfers, `custody_transfer` (a program's seeded vault paying out), messages, responses, PDAs.
- `reference/names-core/lib.rs`: our Names registry, which already holds native LEZ in custody
  (`native_token::custody_transfer`, `native_token::Message::Transfer`, settings PDAs).
- `reference/vest/`: our Vest program; copy its workspace layout (core, program guest, methods,
  cli, deploy, e2e).

DESIGN.md answers, each with file:line evidence from the references:
1. How Wrap takes the caller's LEZ and mints in one transaction (which actor sends what).
2. How Unwrap makes burn-then-release atomic in this actor model (async messages, mailboxes).
   If it can't be atomic, say so plainly and stop after DESIGN.md.
3. The accounts and PDAs (vault, wLEZ definition, settings), and which are fixed forever once
   created (token name, mint authority, anything else).
4. What happens on: unwrap more than you hold, unwrap someone else's wLEZ, wrap 0, a reverted step.

## Phase 2: build

- A Cargo workspace like Vest's: `core/` (messages, state, pure logic with unit tests),
  `program/` (the guest), `methods/`, `cli/` (`wlez create-token | wrap | unwrap | status`),
  `e2e/wlez-e2e.sh` for a fresh standalone LEZ v0.4.1 sequencer, modelled on
  `reference/names-core/wallet-e2e.sh` (boots the sequencer, deploys guests through the program
  loader, funds from LEZ's published local-test account fetched at run time; never hard-code a
  key). Pin `lee_core` etc. to logos-execution-zone tag v0.4.1, as `reference/vest` does.
- Tests to have: the invariant after every step, two users wrapping and unwrapping in turns,
  refused over-unwrap, refused unwrap of another person's wLEZ, wrap 0 refused or a no-op.
- `README.md`: what it is, how to use the CLI, the deploy steps for the testnet listing every
  fixed-forever parameter, and a short "Known limits" list.
- Licence: MIT + Apache-2.0, as in `reference/vest`.

## Commands you may run

- Host-side Rust only, through the laptop build wrapper (builds go to the external SSD):
  `~/logos/laptop-build.sh cargo test --offline -p <crate>` and
  `~/logos/laptop-build.sh cargo check --offline -p <crate>`. The RISC Zero guest can't build on
  this laptop: leave `program/` and `methods/` compiling only where they can, and say in your
  report what still needs the guest build (Claude runs it on another machine).
- `git status`, `git diff`, `git add`, `git commit` in this folder.
- `ls`, `cat`, `grep`, `head`, `tail`, `wc`.

Not allowed: network access, `ssh`, `git push`, installing anything, reading or writing outside
this folder (except the build wrapper's own output), any wallet or key file.

## Finish

Commit your work with clear messages. Write `neon-job/REPORT.md`: what's built, test results
(the exact commands and their last lines), how Unwrap stays atomic, the fixed-forever
parameters, what still needs the guest build and the local-chain e2e, and known limits. Then stop.
