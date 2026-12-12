//! `wlez`: CLI for wrapped LEZ (wLEZ) on LEZ v0.4.1.
//!
//! Signs and sends transactions directly through the user's LEZ v0.4.1 wallet (`WalletCore`).
//!
//! Commands:
//! - `wlez create-token`: one-time `CreateToken` initialization (signed by the program header key)
//! - `wlez wrap`: wrap native LEZ 1:1 into wLEZ
//! - `wlez unwrap`: burn wLEZ and release native LEZ 1:1 from the vault
//! - `wlez status`: read on-chain settings, vault LEZ, wLEZ supply, invariant, and optional balances
//! - `wlez pdas`: derive deterministic PDA addresses and seeds offline
//! - `wlez image-id`: compute RISC Zero guest image ID and segment count offline
//! - `wlez wallet`: pass through to the embedded LEZ v0.4.1 wallet CLI

mod lez;
mod network;
mod rpc;
mod tx;

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use lee_core::account::AccountId;
use serde::Serialize;
use wlez_core::{
    burn_holding_seed, check_backing_invariant, definition_seed, settings_seed, vault_seed, Pdas,
    DEFAULT_TOKEN_NAME,
};

use crate::lez::{FeeEstimate, LastTx, LezClient};
use crate::network::{load_profile, parse_account_id, resolve_zone_id, NetworkProfile};
use crate::tx::TxPlan;

#[derive(Parser, Debug)]
#[command(name = "wlez", version, about = "Wrapped LEZ (wLEZ) CLI for LEZ v0.4.1")]
struct Cli {
    /// Network profile name (`testnet`, `local`) or path to a JSON profile file.
    #[arg(long, env = "WLEZ_NETWORK", global = true)]
    network: Option<String>,

    /// Override the LEZ v0.4.1 sequencer JSON-RPC URL from the network profile.
    #[arg(long, env = "WLEZ_RPC", global = true)]
    rpc: Option<String>,

    /// LEZ v0.4.1 wallet directory holding `storage.json` and `wallet_config.json`.
    #[arg(long, env = "LEE_WALLET_HOME_DIR", global = true)]
    wallet_home: Option<PathBuf>,

    /// Deployed wLEZ program account ID (overrides the network profile's `programs.wlez_program`).
    #[arg(long, env = "WLEZ_PROGRAM", global = true)]
    program: Option<String>,

    /// Expected LEZ v0.4.1 zone ID (64 hex chars; overrides the network profile's `zone_id`).
    #[arg(long, env = "WLEZ_ZONE_ID", global = true)]
    zone_id: Option<String>,

    /// Maximum execution gas for public transactions (defaults to the wallet's setting).
    #[arg(long, env = "WLEZ_GAS_LIMIT", global = true)]
    gas_limit: Option<u64>,

    /// Show exactly what will be signed (accounts, amounts, fee estimate) and send nothing.
    #[arg(long, global = true)]
    dry_run: bool,

    /// Sign and send without prompting, wait for block inclusion, and print tx hash + new balances.
    #[arg(long, short = 'y', global = true)]
    yes: bool,

    /// Print machine-readable JSON output.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// One-time initialization: creates the wLEZ token definition (total_supply = 0) and pins
    /// the token program in the write-once settings PDA. Must be signed by the program header key.
    CreateToken {
        /// Canonical LEZ v0.4.1 token program account ID (defaults to the network profile's `programs.token`).
        #[arg(long, env = "WLEZ_TOKEN_PROGRAM")]
        token_program: Option<String>,

        /// Immutable token name (1..=64 UTF-8 bytes).
        #[arg(long, default_value = DEFAULT_TOKEN_NAME)]
        name: String,
    },

    /// Wrap `amount` native LEZ (base units) into `amount` wLEZ 1:1.
    Wrap {
        /// Amount in base units (must be > 0).
        amount: u128,

        /// Sender account providing native LEZ (and default wLEZ holding).
        #[arg(long)]
        from: String,

        /// Destination wLEZ holding account (defaults to `--from`).
        #[arg(long)]
        holding: Option<String>,

        /// Token program ID (defaults to on-chain settings, then the network profile).
        #[arg(long, env = "WLEZ_TOKEN_PROGRAM")]
        token_program: Option<String>,

        /// Also sign `--holding` so an uninitialized holding is opened automatically.
        #[arg(long)]
        init_holding: bool,
    },

    /// Burn `amount` wLEZ and release `amount` native LEZ from the vault 1:1.
    Unwrap {
        /// Amount in base units (must be > 0).
        amount: u128,

        /// Account holding the wLEZ to burn (must sign the transaction).
        #[arg(long)]
        from: String,

        /// Recipient account for the released native LEZ (defaults to `--from`).
        #[arg(long)]
        to: Option<String>,

        /// Token program ID (defaults to on-chain settings, then the network profile).
        #[arg(long, env = "WLEZ_TOKEN_PROGRAM")]
        token_program: Option<String>,

        /// Sign as this account instead of `--from` (for negative authorization testing).
        #[arg(long, hide = true)]
        as_account: Option<String>,
    },

    /// Read on-chain wLEZ status, vault LEZ balance, wLEZ total_supply, and backing invariant.
    Status {
        /// Optional user account to also query native LEZ and wLEZ holding balances.
        #[arg(long)]
        account: Option<String>,
    },

    /// Derive and display the deterministic PDAs for a deployed wLEZ program ID.
    Pdas,

    /// Compute `<image_id> <segments> <path>` for guest ELF file(s) offline.
    ImageId {
        #[arg(required = true)]
        elfs: Vec<PathBuf>,
    },

    /// Pass through to the LEZ v0.4.1 wallet CLI (accounts, auth-transfer, program-loader).
    Wallet {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Serialize)]
struct StatusReport {
    program: String,
    initialized: bool,
    settings_pda: String,
    vault_pda: String,
    definition_pda: String,
    burn_holding_pda: String,
    token_program: Option<String>,
    name: Option<String>,
    mint_authority: Option<String>,
    vault_native_lez: u128,
    wlez_total_supply: Option<u128>,
    burn_holding_balance: Option<u128>,
    invariant_ok: Option<bool>,
    account: Option<AccountStatus>,
}

#[derive(Serialize)]
struct AccountStatus {
    account: String,
    native_lez: u128,
    wlez_balance: Option<u128>,
    holding_definition: Option<String>,
}

#[derive(Serialize)]
struct DryRunOutput<'a> {
    dry_run: bool,
    sent: bool,
    plan: &'a TxPlan,
    fee_estimate: Option<&'a FeeEstimate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fee_note: Option<String>,
}

#[derive(Serialize)]
struct SendOutput<'a> {
    action: &'a str,
    tx_hash: &'a str,
    block: u64,
    timestamp: u64,
    vault_native_lez: u128,
    wlez_total_supply: Option<u128>,
    invariant_ok: Option<bool>,
    balances: Vec<AccountStatus>,
}

struct EffectiveContext {
    profile: Option<NetworkProfile>,
    rpc: Option<String>,
    zone_id: Option<[u8; 32]>,
}

impl EffectiveContext {
    fn from_cli(cli: &Cli) -> Result<Self, String> {
        let profile = match cli.network.as_deref() {
            Some(spec) => Some(load_profile(spec)?),
            None => None,
        };
        let rpc = cli
            .rpc
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                profile
                    .as_ref()
                    .map(|p| p.rpc.clone())
                    .filter(|s| !s.is_empty())
            });
        let zone_id = match rpc.as_deref() {
            Some(url) => resolve_zone_id(
                cli.zone_id.as_deref(),
                profile.as_ref(),
                url,
                cli.rpc.is_some(),
            )?,
            None => match cli.zone_id.as_deref() {
                Some(z) => Some(network::parse_hex32(z, "--zone-id")?),
                None => match profile.as_ref() {
                    Some(p) => p.zone_id_bytes()?,
                    None => None,
                },
            },
        };
        Ok(Self {
            profile,
            rpc,
            zone_id,
        })
    }

    fn require_rpc(&self, action: &str) -> Result<&str, String> {
        self.rpc.as_deref().ok_or_else(|| {
            format!("--network <testnet|local|path> or --rpc <url> (or WLEZ_RPC) is required for {action}")
        })
    }

    fn require_program(&self, cli: &Cli) -> Result<AccountId, String> {
        if let Some(raw) = cli.program.as_deref() {
            return parse_account_id(raw);
        }
        if let Some(id) = self.profile.as_ref().and_then(|p| p.wlez_program) {
            return Ok(id);
        }
        let hint = match &self.profile {
            Some(p) => format!(
                "programs.wlez_program is empty in network profile '{}' ({}); pass --program <id> or fill it in after deploy",
                p.name, p.source
            ),
            None => "--program <account-id> (or WLEZ_PROGRAM, or a --network profile with programs.wlez_program) is required".to_owned(),
        };
        Err(hint)
    }

    fn resolve_token_program_for_create(&self, explicit: Option<&str>) -> Result<AccountId, String> {
        if let Some(raw) = explicit {
            return parse_account_id(raw);
        }
        if let Some(id) = self.profile.as_ref().and_then(|p| p.token_program) {
            return Ok(id);
        }
        Err(
            "--token-program <id> (or a --network profile with programs.token) is required for create-token"
                .to_owned(),
        )
    }

    fn resolve_token_program_for_tx(
        &self,
        cli: &Cli,
        program: AccountId,
        explicit: Option<&str>,
    ) -> Result<AccountId, String> {
        if let Some(raw) = explicit {
            return parse_account_id(raw);
        }
        // Pure offline dry-run (no wallet): prefer the profile without making any network call.
        if cli.dry_run && cli.wallet_home.is_none() {
            if let Some(id) = self.profile.as_ref().and_then(|p| p.token_program) {
                return Ok(id);
            }
        }
        if let Some(rpc_url) = self.rpc.as_deref() {
            match rpc::fetch_settings(rpc_url, program) {
                Ok(Some(settings)) => return Ok(settings.token_program),
                Ok(None) if cli.dry_run => {
                    if let Some(id) = self.profile.as_ref().and_then(|p| p.token_program) {
                        return Ok(id);
                    }
                    return Err(format!(
                        "wLEZ program {program} is not initialized yet (run create-token)"
                    ));
                }
                Ok(None) => {
                    return Err(format!(
                        "wLEZ program {program} is not initialized yet (run create-token)"
                    ));
                }
                Err(_) if cli.dry_run => {
                    if let Some(id) = self.profile.as_ref().and_then(|p| p.token_program) {
                        return Ok(id);
                    }
                }
                Err(err) => return Err(err),
            }
        }
        if let Some(id) = self.profile.as_ref().and_then(|p| p.token_program) {
            return Ok(id);
        }
        Err(
            "provide --token-program <id>, a --network profile with programs.token, or --rpc <url> to read on-chain settings"
                .to_owned(),
        )
    }
}

fn fetch_account_status(
    rpc_url: &str,
    program: AccountId,
    token_program: Option<AccountId>,
    acct: AccountId,
) -> Result<AccountStatus, String> {
    let pdas = Pdas::derive(&program);
    let native_lez = rpc::fetch_native_balance(rpc_url, acct)?;
    let (wlez_balance, holding_definition) = if let Some(tp) = token_program {
        match rpc::fetch_token_holding(rpc_url, tp, acct)? {
            Some(h) => (
                (h.definition_id == pdas.definition).then_some(h.balance),
                Some(h.definition_id.to_string()),
            ),
            None => (Some(0), None),
        }
    } else {
        (None, None)
    };
    Ok(AccountStatus {
        account: acct.to_string(),
        native_lez,
        wlez_balance,
        holding_definition,
    })
}

fn format_dry_run(
    cli: &Cli,
    plan: &TxPlan,
    fee: Option<&FeeEstimate>,
    fee_note: Option<String>,
) -> Result<String, String> {
    if cli.json {
        let out = DryRunOutput {
            dry_run: true,
            sent: false,
            plan,
            fee_estimate: fee,
            fee_note,
        };
        return serde_json::to_string_pretty(&out).map_err(|e| e.to_string());
    }
    let mut s = String::new();
    let _ = writeln!(s, "DRY RUN (nothing signed or sent)");
    let _ = writeln!(s, "action:       {}", plan.action);
    if let Some(rpc) = &plan.rpc {
        let _ = writeln!(s, "rpc:          {rpc}");
    }
    if let Some(zone) = &plan.zone_id {
        let _ = writeln!(s, "zone_id:      {zone}");
    }
    let _ = writeln!(s, "program:      {}", plan.program_id);
    let _ = writeln!(s, "token_prog:   {}", plan.token_program_id);
    if let Some(name) = &plan.token_name {
        let _ = writeln!(s, "token_name:   {name}");
    }
    if let Some(from) = &plan.from {
        let _ = writeln!(s, "from:         {from}");
    }
    if let Some(to) = &plan.to {
        let _ = writeln!(s, "to:           {to}");
    }
    if let Some(amount) = plan.amount {
        let _ = writeln!(s, "amount:       {amount}");
    }
    let _ = writeln!(
        s,
        "root actor:   ({}, {})",
        plan.root_account_id, plan.root_program_account_id
    );
    let _ = writeln!(s, "signers:      {}", plan.signers.join(", "));
    let _ = writeln!(s, "accounts:");
    for a in &plan.declared_actors {
        let role = if a.signer { "Signer" } else { "Read/Write" };
        let _ = writeln!(
            s,
            "  - ({}, {}) [{}]",
            a.account_id, a.program_account_id, role
        );
    }
    let _ = writeln!(s, "instruction:  {}", plan.instruction_borsh_hex);
    if let Some(est) = fee {
        let _ = writeln!(s, "fee_estimate:");
        let _ = writeln!(s, "  payer:      {}", est.payer);
        let _ = writeln!(s, "  fee:        {}", est.fee_at_head);
        let _ = writeln!(s, "  reserve:    {}", est.reserve_at_head);
        if let Some(bal) = est.payer_balance {
            let _ = writeln!(s, "  payer_lez:  {bal}");
        }
        if let Some(rev) = &est.revert_reason {
            let _ = writeln!(s, "  WARNING:    simulation reverted: {rev}");
        }
    } else if let Some(note) = fee_note {
        let _ = writeln!(s, "fee_estimate: {note}");
    }
    Ok(s.trim_end().to_owned())
}

fn format_send_result(
    cli: &Cli,
    plan: &TxPlan,
    tx: &LastTx,
    rpc_url: &str,
    accounts_to_report: &[AccountId],
) -> Result<String, String> {
    let pdas = Pdas::derive(&plan.program);
    let vault_native_lez = rpc::fetch_native_balance(rpc_url, pdas.vault)?;
    let def = rpc::fetch_token_definition(rpc_url, plan.token_program, pdas.definition)?;
    let wlez_total_supply = def.as_ref().map(|d| d.total_supply);
    let invariant_ok =
        wlez_total_supply.map(|sup| check_backing_invariant(vault_native_lez, sup).is_ok());

    let mut seen = Vec::new();
    let mut balances = Vec::new();
    for &acct in accounts_to_report {
        if seen.contains(&acct) {
            continue;
        }
        seen.push(acct);
        balances.push(fetch_account_status(
            rpc_url,
            plan.program,
            Some(plan.token_program),
            acct,
        )?);
    }

    if cli.json {
        let out = SendOutput {
            action: &plan.action,
            tx_hash: &tx.hash,
            block: tx.block,
            timestamp: tx.timestamp,
            vault_native_lez,
            wlez_total_supply,
            invariant_ok,
            balances,
        };
        return serde_json::to_string_pretty(&out).map_err(|e| e.to_string());
    }

    let mut s = String::new();
    let _ = writeln!(s, "action:           {}", plan.action);
    let _ = writeln!(s, "tx_hash:          {}", tx.hash);
    let _ = writeln!(s, "block:            {}", tx.block);
    let _ = writeln!(s, "timestamp:        {}", tx.timestamp);
    let _ = writeln!(s, "vault_native_lez: {vault_native_lez}");
    if let Some(sup) = wlez_total_supply {
        let _ = writeln!(s, "wlez_supply:      {sup}");
    }
    if let Some(ok) = invariant_ok {
        let _ = writeln!(
            s,
            "invariant:        {}",
            if ok {
                "OK (vault_native_lez == wlez_supply)"
            } else {
                "MISMATCH"
            }
        );
    }
    for b in &balances {
        let _ = writeln!(s, "account:          {}", b.account);
        let _ = writeln!(s, "  native_lez:     {}", b.native_lez);
        if let Some(wb) = b.wlez_balance {
            let _ = writeln!(s, "  wlez_balance:   {wb}");
        } else if let Some(def_id) = &b.holding_definition {
            let _ = writeln!(s, "  holding:        different token ({def_id})");
        }
    }
    Ok(s.trim_end().to_owned())
}

fn confirm_interactive() -> Result<bool, String> {
    print!("Type 'yes' to sign and broadcast this transaction: ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    match io::stdin().read_line(&mut answer) {
        Ok(0) => Ok(false),
        Ok(_) => Ok(answer.trim() == "yes"),
        Err(e) => Err(e.to_string()),
    }
}

fn execute_write(
    cli: &Cli,
    ctx: &EffectiveContext,
    plan: &TxPlan,
    accounts_to_report: &[AccountId],
) -> Result<String, String> {
    if cli.dry_run && cli.yes {
        return Err("cannot combine --dry-run and --yes".to_owned());
    }

    // Dry-run path: show accounts, amounts, and live fee estimate (when wallet + RPC are given),
    // and NEVER broadcast.
    if cli.dry_run {
        let (fee, fee_note) = match (ctx.rpc.as_deref(), cli.wallet_home.as_deref()) {
            (Some(rpc_url), Some(wallet_dir)) => {
                let client = LezClient::open(rpc_url, wallet_dir, ctx.zone_id, cli.gas_limit)?;
                let est = client.dry_run_tx(plan)?;
                (Some(est), None)
            }
            (None, _) => (
                None,
                Some("unavailable (pass --network/--rpc and --wallet-home to simulate fee)".into()),
            ),
            (_, None) => (
                None,
                Some("unavailable (pass --wallet-home to simulate on-chain fee)".into()),
            ),
        };
        return format_dry_run(cli, plan, fee.as_ref(), fee_note);
    }

    // Sending path requires both RPC and wallet.
    let rpc_url = ctx.require_rpc(&plan.action)?;
    let wallet_dir = cli.wallet_home.as_deref().ok_or_else(|| {
        format!(
            "--wallet-home <dir> (or LEE_WALLET_HOME_DIR) is required to sign and send {}",
            plan.action
        )
    })?;

    let mut client = LezClient::open(rpc_url, wallet_dir, ctx.zone_id, cli.gas_limit)?;

    // Without --yes, simulate first, print the exact preview, and require typed confirmation.
    if !cli.yes {
        let est = client.dry_run_tx(plan)?;
        let preview = format_dry_run(cli, plan, Some(&est), None)?;
        if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            return Err(format!(
                "{preview}\n\nrefusing to broadcast without --yes in non-interactive mode (pass --dry-run to inspect or --yes to send)"
            ));
        }
        println!("{preview}");
        if !confirm_interactive()? {
            return Ok("aborted (nothing sent)".to_owned());
        }
    }

    // CreateToken is signed by the program header account, which pays its own fee on LEZ v0.4.1.
    if plan.action == "create-token" {
        let held = rpc::fetch_native_balance(rpc_url, plan.program)?;
        if held == 0 {
            return Err(format!(
                "the wLEZ program account {} pays the create-token fee and currently holds 0 LEZ; fund it first (e.g. 1000000 LEZ) via `wlez wallet auth-transfer send --from Public/<payer> --to Public/{} --amount 1000000`",
                plan.program, plan.program
            ));
        }
    }

    let sent = client.send_tx(plan)?;
    let last = client.last_tx().unwrap_or(&sent);
    format_send_result(cli, plan, last, rpc_url, accounts_to_report)
}

fn run(cli: &Cli) -> Result<String, String> {
    if let Command::ImageId { elfs } = &cli.command {
        let mut lines = Vec::with_capacity(elfs.len());
        for path in elfs {
            let bytes =
                std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let (id, segments) =
                lez::image_id(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
            lines.push(format!("{id} {segments} {}", path.display()));
        }
        return Ok(lines.join("\n"));
    }

    let ctx = EffectiveContext::from_cli(cli)?;

    if let Command::Wallet { args } = &cli.command {
        let rpc_url = ctx.require_rpc("wallet")?;
        let wallet_dir = cli.wallet_home.as_deref().ok_or_else(|| {
            "--wallet-home <dir> (or LEE_WALLET_HOME_DIR) is required for wallet".to_owned()
        })?;
        let mut forwarded = args.clone();
        if cli.dry_run && !forwarded.iter().any(|a| a == "--dry-run") {
            forwarded.insert(0, "--dry-run".to_owned());
        }
        lez::wallet_cli(rpc_url, wallet_dir, ctx.zone_id, forwarded)?;
        return Ok(String::new());
    }

    match &cli.command {
        Command::Pdas => {
            let program = ctx.require_program(cli)?;
            let pdas = Pdas::derive(&program);
            if cli.json {
                let out = serde_json::json!({
                    "program": program.to_string(),
                    "settings_pda": pdas.settings.to_string(),
                    "settings_seed": hex::encode(settings_seed().as_bytes()),
                    "vault_pda": pdas.vault.to_string(),
                    "vault_seed": hex::encode(vault_seed().as_bytes()),
                    "definition_pda": pdas.definition.to_string(),
                    "definition_seed": hex::encode(definition_seed().as_bytes()),
                    "burn_holding_pda": pdas.burn_holding.to_string(),
                    "burn_holding_seed": hex::encode(burn_holding_seed().as_bytes()),
                });
                serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
            } else {
                Ok([
                    format!("program:          {program}"),
                    format!("settings_pda:     {}", pdas.settings),
                    format!("vault_pda:        {}", pdas.vault),
                    format!("definition_pda:   {}", pdas.definition),
                    format!("burn_holding_pda: {}", pdas.burn_holding),
                ]
                .join("\n"))
            }
        }
        Command::CreateToken {
            token_program,
            name,
        } => {
            let program = ctx.require_program(cli)?;
            let tp = ctx.resolve_token_program_for_create(token_program.as_deref())?;
            let plan = tx::plan_create_token(
                program,
                tp,
                name.clone(),
                ctx.rpc.as_deref(),
                ctx.zone_id,
            )?;
            execute_write(cli, &ctx, &plan, &[program])
        }
        Command::Wrap {
            amount,
            from,
            holding,
            token_program,
            init_holding,
        } => {
            let program = ctx.require_program(cli)?;
            let tp = ctx.resolve_token_program_for_tx(cli, program, token_program.as_deref())?;
            let from_id = parse_account_id(from)?;
            let holding_id = match holding.as_deref() {
                Some(h) => parse_account_id(h)?,
                None => from_id,
            };
            let sign_holding = *init_holding || holding_id == from_id;
            let plan = tx::plan_wrap(
                program,
                tp,
                from_id,
                holding_id,
                *amount,
                sign_holding,
                ctx.rpc.as_deref(),
                ctx.zone_id,
            )?;
            execute_write(cli, &ctx, &plan, &[from_id, holding_id])
        }
        Command::Unwrap {
            amount,
            from,
            to,
            token_program,
            as_account,
        } => {
            let program = ctx.require_program(cli)?;
            let tp = ctx.resolve_token_program_for_tx(cli, program, token_program.as_deref())?;
            let from_id = parse_account_id(from)?;
            let to_id = match to.as_deref() {
                Some(t) => parse_account_id(t)?,
                None => from_id,
            };
            let signer_override = match as_account.as_deref() {
                Some(a) => Some(parse_account_id(a)?),
                None => None,
            };
            let plan = tx::plan_unwrap(
                program,
                tp,
                from_id,
                to_id,
                *amount,
                signer_override,
                ctx.rpc.as_deref(),
                ctx.zone_id,
            )?;
            execute_write(cli, &ctx, &plan, &[from_id, to_id])
        }
        Command::Status { account } => {
            let program = ctx.require_program(cli)?;
            let rpc_url = ctx.require_rpc("status")?;
            let pdas = Pdas::derive(&program);
            let settings = rpc::fetch_settings(rpc_url, program)?;
            let vault_native_lez = rpc::fetch_native_balance(rpc_url, pdas.vault)?;

            let (
                token_program,
                name,
                mint_authority,
                wlez_total_supply,
                burn_holding_balance,
                invariant_ok,
            ) = if let Some(ref s) = settings {
                let def = rpc::fetch_token_definition(rpc_url, s.token_program, s.definition)?;
                let burn_h =
                    rpc::fetch_token_holding(rpc_url, s.token_program, pdas.burn_holding)?;
                let supply = def.as_ref().map(|d| d.total_supply);
                let auth = def
                    .as_ref()
                    .and_then(|d| d.authority.map(|a| a.to_string()));
                let inv = supply.map(|sup| check_backing_invariant(vault_native_lez, sup).is_ok());
                (
                    Some(s.token_program.to_string()),
                    Some(s.name.clone()),
                    auth,
                    supply,
                    burn_h.map(|h| h.balance),
                    inv,
                )
            } else {
                (None, None, None, None, None, None)
            };

            let account_status = if let Some(acct_raw) = account.as_deref() {
                let acct = parse_account_id(acct_raw)?;
                Some(fetch_account_status(
                    rpc_url,
                    program,
                    settings.as_ref().map(|s| s.token_program),
                    acct,
                )?)
            } else {
                None
            };

            let report = StatusReport {
                program: program.to_string(),
                initialized: settings.is_some(),
                settings_pda: pdas.settings.to_string(),
                vault_pda: pdas.vault.to_string(),
                definition_pda: pdas.definition.to_string(),
                burn_holding_pda: pdas.burn_holding.to_string(),
                token_program,
                name,
                mint_authority,
                vault_native_lez,
                wlez_total_supply,
                burn_holding_balance,
                invariant_ok,
                account: account_status,
            };

            if cli.json {
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
            } else {
                let mut s = String::new();
                let _ = writeln!(s, "program:          {}", report.program);
                let _ = writeln!(
                    s,
                    "status:           {}",
                    if report.initialized {
                        "initialized"
                    } else {
                        "uninitialized"
                    }
                );
                let _ = writeln!(s, "settings_pda:     {}", report.settings_pda);
                let _ = writeln!(s, "vault_pda:        {}", report.vault_pda);
                let _ = writeln!(s, "definition_pda:   {}", report.definition_pda);
                let _ = writeln!(s, "burn_holding_pda: {}", report.burn_holding_pda);
                if let Some(tp) = &report.token_program {
                    let _ = writeln!(s, "token_program:    {tp}");
                }
                if let Some(n) = &report.name {
                    let _ = writeln!(s, "token_name:       {n}");
                }
                if let Some(a) = &report.mint_authority {
                    let _ = writeln!(s, "mint_authority:   {a}");
                }
                let _ = writeln!(s, "vault_native_lez: {}", report.vault_native_lez);
                if let Some(sup) = report.wlez_total_supply {
                    let _ = writeln!(s, "wlez_supply:      {sup}");
                }
                if let Some(bh) = report.burn_holding_balance {
                    let _ = writeln!(s, "burn_holding_bal: {bh}");
                }
                if let Some(ok) = report.invariant_ok {
                    let _ = writeln!(
                        s,
                        "invariant:        {}",
                        if ok {
                            "OK (vault_native_lez == wlez_supply)"
                        } else {
                            "MISMATCH"
                        }
                    );
                }
                if let Some(a) = &report.account {
                    let _ = writeln!(s, "account:          {}", a.account);
                    let _ = writeln!(s, "  native_lez:     {}", a.native_lez);
                    if let Some(wb) = a.wlez_balance {
                        let _ = writeln!(s, "  wlez_balance:   {wb}");
                    } else if let Some(def) = &a.holding_definition {
                        let _ = writeln!(s, "  holding:        different token ({def})");
                    }
                }
                Ok(s.trim_end().to_owned())
            }
        }
        Command::ImageId { .. } | Command::Wallet { .. } => unreachable!(),
    }
}

fn main() {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(out) => {
            if !out.is_empty() {
                println!("{out}");
            }
        }
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const PROG: AccountId = AccountId::new([0x11; 32]);
    const TOKEN: AccountId = AccountId::new([0x22; 32]);
    const ALICE: AccountId = AccountId::new([0x33; 32]);
    const BOB: AccountId = AccountId::new([0x44; 32]);

    /// Parse CLI args and clear any ambient `WLEZ_*` / `LEE_WALLET_HOME_DIR` env vars for
    /// flags not explicitly present in `args`, so tests stay isolated from the host shell.
    fn parse_isolated(args: &[&str]) -> Cli {
        let mut cli = Cli::try_parse_from(args).unwrap();
        if !args.contains(&"--network") {
            cli.network = None;
        }
        if !args.contains(&"--rpc") {
            cli.rpc = None;
        }
        if !args.contains(&"--wallet-home") {
            cli.wallet_home = None;
        }
        if !args.contains(&"--program") {
            cli.program = None;
        }
        if !args.contains(&"--zone-id") {
            cli.zone_id = None;
        }
        if !args.contains(&"--gas-limit") {
            cli.gas_limit = None;
        }
        if !args.contains(&"--token-program") {
            match &mut cli.command {
                Command::CreateToken { token_program, .. }
                | Command::Wrap { token_program, .. }
                | Command::Unwrap { token_program, .. } => {
                    *token_program = None;
                }
                _ => {}
            }
        }
        cli
    }

    #[test]
    fn parses_cli_flags_and_rejects_removed_submit_cmd() {
        let cli = Cli::try_parse_from([
            "wlez",
            "--network",
            "testnet",
            "--rpc",
            "http://127.0.0.1:3230",
            "--wallet-home",
            "/tmp/wlez-wallet",
            "--program",
            &PROG.to_string(),
            "--gas-limit",
            "3000000",
            "--dry-run",
            "wrap",
            "1000",
            "--from",
            &ALICE.to_string(),
            "--holding",
            &BOB.to_string(),
            "--init-holding",
        ])
        .unwrap();

        assert_eq!(cli.network.as_deref(), Some("testnet"));
        assert_eq!(cli.rpc.as_deref(), Some("http://127.0.0.1:3230"));
        assert_eq!(cli.wallet_home, Some(PathBuf::from("/tmp/wlez-wallet")));
        assert_eq!(cli.gas_limit, Some(3_000_000));
        assert!(cli.dry_run);
        assert!(!cli.yes);
        match cli.command {
            Command::Wrap {
                amount,
                init_holding,
                ..
            } => {
                assert_eq!(amount, 1000);
                assert!(init_holding);
            }
            other => panic!("expected Wrap, got {other:?}"),
        }

        // --submit-cmd has been removed.
        let removed = Cli::try_parse_from([
            "wlez",
            "--submit-cmd",
            "cat",
            "--program",
            &PROG.to_string(),
            "pdas",
        ]);
        assert!(removed.is_err(), "--submit-cmd must no longer be accepted");

        // --yes flag parses on write commands.
        let cli_yes = Cli::try_parse_from([
            "wlez",
            "--network",
            "local",
            "--yes",
            "--program",
            &PROG.to_string(),
            "unwrap",
            "500",
            "--from",
            &ALICE.to_string(),
        ])
        .unwrap();
        assert!(cli_yes.yes);
        assert!(!cli_yes.dry_run);
    }

    #[test]
    fn dry_run_cannot_combine_with_yes() {
        let cli = parse_isolated(&[
            "wlez",
            "--network",
            "local",
            "--program",
            &PROG.to_string(),
            "--dry-run",
            "--yes",
            "create-token",
            "--token-program",
            &TOKEN.to_string(),
            "--name",
            "wLEZ",
        ]);
        let err = run(&cli).unwrap_err();
        assert!(err.contains("cannot combine --dry-run and --yes"), "{err}");
    }

    #[test]
    fn offline_dry_run_touches_nothing_and_shows_accounts_and_amounts() {
        let dir = std::env::temp_dir().join(format!(
            "wlez-dryrun-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let profile_path = dir.join("profile.json");
        std::fs::write(
            &profile_path,
            format!(
                r#"{{
                    "name": "test-local",
                    "lez_version": "0.4.1",
                    "rpc": "http://127.0.0.1:1",
                    "programs": {{
                        "wlez_program": "{PROG}",
                        "token": "{TOKEN}"
                    }}
                }}"#
            ),
        )
        .unwrap();

        // create-token --dry-run
        let ct_cli = parse_isolated(&[
            "wlez",
            "--network",
            profile_path.to_str().unwrap(),
            "--dry-run",
            "create-token",
            "--name",
            "wLEZ",
        ]);
        let ct_out = run(&ct_cli).unwrap();
        assert!(ct_out.contains("DRY RUN (nothing signed or sent)"), "{ct_out}");
        assert!(ct_out.contains("action:       create-token"), "{ct_out}");
        assert!(ct_out.contains(&PROG.to_string()), "{ct_out}");
        assert!(ct_out.contains(&TOKEN.to_string()), "{ct_out}");
        assert!(ct_out.contains("fee_estimate:"), "{ct_out}");

        // wrap --dry-run --json
        let wrap_cli = parse_isolated(&[
            "wlez",
            "--network",
            profile_path.to_str().unwrap(),
            "--dry-run",
            "--json",
            "wrap",
            "12345",
            "--from",
            &ALICE.to_string(),
        ]);
        let wrap_out = run(&wrap_cli).unwrap();
        let val: serde_json::Value = serde_json::from_str(&wrap_out).unwrap();
        assert_eq!(val["dry_run"], true);
        assert_eq!(val["sent"], false);
        assert_eq!(val["plan"]["action"], "wrap");
        assert_eq!(val["plan"]["amount"], 12345);
        assert_eq!(val["plan"]["from"], ALICE.to_string());
        assert_eq!(val["plan"]["signers"][0], ALICE.to_string());

        // unwrap --dry-run
        let unwrap_cli = parse_isolated(&[
            "wlez",
            "--network",
            profile_path.to_str().unwrap(),
            "--dry-run",
            "unwrap",
            "6789",
            "--from",
            &ALICE.to_string(),
            "--to",
            &BOB.to_string(),
        ]);
        let unwrap_out = run(&unwrap_cli).unwrap();
        assert!(unwrap_out.contains("DRY RUN (nothing signed or sent)"), "{unwrap_out}");
        assert!(unwrap_out.contains("amount:       6789"), "{unwrap_out}");
        assert!(unwrap_out.contains(&ALICE.to_string()), "{unwrap_out}");
        assert!(unwrap_out.contains(&BOB.to_string()), "{unwrap_out}");

        // Verify dry-run wrote zero extra files into dir.
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1, "dry-run must not create any files: {entries:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dry_run_against_mock_rpc_never_calls_send_transaction() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let methods_seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&methods_seen);

        let handle = std::thread::spawn(move || {
            listener.set_nonblocking(false).ok();
            // Handle at most 1 read call if any arrives; exit once client disconnects or times out.
            if let Ok((mut stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_len = 0usize;
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    line.clear();
                }
                let mut body = vec![0u8; content_len];
                let _ = reader.read_exact(&mut body);
                if let Ok(req) = serde_json::from_slice::<serde_json::Value>(&body) {
                    if let Some(m) = req.get("method").and_then(serde_json::Value::as_str) {
                        seen_clone.lock().unwrap().push(m.to_owned());
                    }
                }
                let resp = r#"{"jsonrpc":"2.0","id":1,"result":null}"#;
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                );
                let _ = stream.write_all(http.as_bytes());
            }
        });

        let rpc_url = format!("http://{addr}");
        let cli = parse_isolated(&[
            "wlez",
            "--rpc",
            &rpc_url,
            "--program",
            &PROG.to_string(),
            "--dry-run",
            "wrap",
            "500",
            "--from",
            &ALICE.to_string(),
            "--token-program",
            &TOKEN.to_string(),
        ]);
        let out = run(&cli).unwrap();
        assert!(out.contains("DRY RUN (nothing signed or sent)"));
        // Drop the listener thread cleanly by waking it if it never received a connection.
        let _ = std::net::TcpStream::connect(addr);
        let _ = handle.join();

        let seen = methods_seen.lock().unwrap();
        assert!(
            !seen.iter().any(|m| m == "sendTransaction"),
            "dry-run must never call sendTransaction, saw: {seen:?}"
        );
        assert!(
            seen.is_empty(),
            "dry-run with explicit --token-program and no wallet should make zero RPC calls, saw: {seen:?}"
        );
    }

    #[test]
    fn testnet_profile_reads_token_program_without_hardcoding() {
        let cli = parse_isolated(&[
            "wlez",
            "--network",
            "testnet",
            "--program",
            &PROG.to_string(),
            "--dry-run",
            "create-token",
            "--name",
            "wLEZ",
        ]);
        let out = run(&cli).unwrap();
        assert!(
            out.contains("FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y"),
            "should read canonical testnet token program from profile: {out}"
        );
        assert!(
            out.contains("52a0e23142834d7fd34215a14622015982d3c0b2e5c0252a74addf9bb6671bcb"),
            "should include pinned testnet zone_id from profile: {out}"
        );
    }

    #[test]
    fn rpc_override_replaces_profile_rpc_and_drops_testnet_zone_pin() {
        let cli = parse_isolated(&[
            "wlez",
            "--network",
            "testnet",
            "--rpc",
            "http://127.0.0.1:9999",
            "--program",
            &PROG.to_string(),
            "--dry-run",
            "--json",
            "create-token",
            "--name",
            "wLEZ",
        ]);
        let out = run(&cli).unwrap();
        let val: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(val["plan"]["rpc"], "http://127.0.0.1:9999");
        assert!(val["plan"]["zone_id"].is_null());
    }

    #[test]
    fn write_without_wallet_home_refuses_to_send() {
        let cli = parse_isolated(&[
            "wlez",
            "--network",
            "local",
            "--program",
            &PROG.to_string(),
            "--yes",
            "wrap",
            "100",
            "--from",
            &ALICE.to_string(),
            "--token-program",
            &TOKEN.to_string(),
        ]);
        let err = run(&cli).unwrap_err();
        assert!(err.contains("--wallet-home"), "{err}");
    }

    #[test]
    fn parses_all_subcommands_and_rejects_missing_required_args() {
        // create-token defaults token name to "wLEZ"
        let ct = parse_isolated(&["wlez", "--network", "testnet", "create-token"]);
        match ct.command {
            Command::CreateToken {
                token_program,
                name,
            } => {
                assert!(token_program.is_none());
                assert_eq!(name, DEFAULT_TOKEN_NAME);
            }
            other => panic!("expected CreateToken, got {other:?}"),
        }

        // status with optional --account and --json
        let st = parse_isolated(&[
            "wlez",
            "--network",
            "testnet",
            "--json",
            "status",
            "--account",
            &ALICE.to_string(),
        ]);
        assert!(st.json);
        match st.command {
            Command::Status { account } => assert_eq!(account.as_deref(), Some(ALICE.to_string().as_str())),
            other => panic!("expected Status, got {other:?}"),
        }

        // pdas subcommand
        let pdas = parse_isolated(&["wlez", "--program", &PROG.to_string(), "--json", "pdas"]);
        assert!(matches!(pdas.command, Command::Pdas));

        // image-id with multiple paths
        let img = parse_isolated(&["wlez", "image-id", "a.bin", "b.bin"]);
        match img.command {
            Command::ImageId { elfs } => {
                assert_eq!(elfs, vec![PathBuf::from("a.bin"), PathBuf::from("b.bin")]);
            }
            other => panic!("expected ImageId, got {other:?}"),
        }

        // wallet passthrough preserves hyphenated flags
        let w = parse_isolated(&[
            "wlez",
            "--network",
            "local",
            "--wallet-home",
            "/tmp/w",
            "wallet",
            "account",
            "get",
            "--account-id",
            &format!("Public/{ALICE}"),
            "--keys",
        ]);
        match w.command {
            Command::Wallet { args } => {
                assert_eq!(
                    args,
                    vec![
                        "account",
                        "get",
                        "--account-id",
                        &format!("Public/{ALICE}"),
                        "--keys"
                    ]
                );
            }
            other => panic!("expected Wallet, got {other:?}"),
        }

        // Missing required args are rejected by clap.
        assert!(Cli::try_parse_from(["wlez", "wrap", "100"]).is_err());
        assert!(Cli::try_parse_from(["wlez", "wrap", "--from", &ALICE.to_string()]).is_err());
        assert!(Cli::try_parse_from(["wlez", "unwrap", "100"]).is_err());
        assert!(Cli::try_parse_from(["wlez", "image-id"]).is_err());
    }

    #[test]
    fn testnet_profile_without_wlez_program_refuses_without_hardcoding() {
        let cli = parse_isolated(&[
            "wlez",
            "--network",
            "testnet",
            "--dry-run",
            "wrap",
            "100",
            "--from",
            &ALICE.to_string(),
        ]);
        let err = run(&cli).unwrap_err();
        assert!(
            err.contains("programs.wlez_program is empty"),
            "expected clear message when wlez_program is unset: {err}"
        );
    }

    #[test]
    fn dry_run_with_missing_wallet_dir_refuses_without_creating_files() {
        let missing = std::env::temp_dir().join(format!(
            "wlez-missing-wallet-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(!missing.exists());

        let cli = parse_isolated(&[
            "wlez",
            "--network",
            "local",
            "--program",
            &PROG.to_string(),
            "--wallet-home",
            missing.to_str().unwrap(),
            "--dry-run",
            "wrap",
            "500",
            "--from",
            &ALICE.to_string(),
            "--token-program",
            &TOKEN.to_string(),
        ]);
        let err = run(&cli).unwrap_err();
        assert!(err.contains("missing storage.json"), "{err}");
        assert!(
            !missing.exists(),
            "dry-run must not create a missing wallet directory"
        );
    }

    #[test]
    fn dry_run_discovers_settings_via_read_only_rpc_and_never_broadcasts() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let methods_seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&methods_seen);

        let settings_bytes = wlez_core::WlezState::Settings(wlez_core::Settings {
            version: wlez_core::STATE_VERSION,
            token_program: TOKEN,
            definition: Pdas::derive(&PROG).definition,
            name: "wLEZ".to_owned(),
        })
        .encode();
        let resp_body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "nonce": 0,
                "data": {
                    "actor_states": {
                        PROG.to_string(): settings_bytes,
                    }
                }
            }
        })
        .to_string();

        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_len = 0usize;
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    line.clear();
                }
                let mut body = vec![0u8; content_len];
                let _ = reader.read_exact(&mut body);
                if let Ok(req) = serde_json::from_slice::<serde_json::Value>(&body) {
                    if let Some(m) = req.get("method").and_then(serde_json::Value::as_str) {
                        seen_clone.lock().unwrap().push(m.to_owned());
                    }
                }
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(http.as_bytes());
            }
        });

        let rpc_url = format!("http://{addr}");
        let cli = parse_isolated(&[
            "wlez",
            "--rpc",
            &rpc_url,
            "--program",
            &PROG.to_string(),
            "--dry-run",
            "--json",
            "wrap",
            "2500",
            "--from",
            &ALICE.to_string(),
        ]);
        let out = run(&cli).unwrap();
        let _ = handle.join();

        let val: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(val["dry_run"], true);
        assert_eq!(val["sent"], false);
        assert_eq!(val["plan"]["token_program_id"], TOKEN.to_string());
        assert_eq!(val["plan"]["amount"], 2500);

        let seen = methods_seen.lock().unwrap();
        assert_eq!(*seen, vec!["getAccountView"]);
    }
}
