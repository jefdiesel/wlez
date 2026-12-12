//! `wlez`: CLI for wrapped LEZ (wLEZ) on LEZ v0.4.1.
//!
//! Commands:
//! - `wlez create-token`: build (and optionally submit) the one-time `CreateToken` call
//! - `wlez wrap`: wrap native LEZ 1:1 into wLEZ
//! - `wlez unwrap`: burn wLEZ and release native LEZ 1:1 from the vault
//! - `wlez status`: read on-chain settings, vault LEZ, wLEZ supply, invariant, and optional account balances
//! - `wlez pdas`: print deterministic PDA addresses and seeds for a deployed wLEZ program

mod rpc;
mod tx;

use clap::{Parser, Subcommand};
use lee_core::account::AccountId;
use serde::Serialize;
use wlez_core::{
    burn_holding_seed, check_backing_invariant, definition_seed, settings_seed, vault_seed, Pdas,
    DEFAULT_TOKEN_NAME,
};

#[derive(Parser, Debug)]
#[command(name = "wlez", version, about = "Wrapped LEZ (wLEZ) CLI for LEZ v0.4.1")]
struct Cli {
    /// LEZ v0.4.1 sequencer JSON-RPC URL (e.g. https://testnet.lez.logos.co or http://127.0.0.1:3230).
    #[arg(long, env = "WLEZ_RPC", global = true)]
    rpc: Option<String>,

    /// Deployed wLEZ program account ID (base58, optional Public/ prefix, or 64-char hex).
    #[arg(long, env = "WLEZ_PROGRAM", global = true)]
    program: Option<String>,

    /// Print machine-readable JSON output.
    #[arg(long, global = true)]
    json: bool,

    /// Print the transaction plan without submitting.
    #[arg(long, global = true)]
    dry_run: bool,

    /// External shell command that reads a JSON TxPlan on stdin and submits it to LEZ.
    #[arg(long, env = "WLEZ_SUBMIT_CMD", global = true)]
    submit_cmd: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// One-time initialization: creates the wLEZ token definition (total_supply = 0) and pins
    /// the token program in the write-once settings PDA. Must be signed by the program header key.
    CreateToken {
        /// Canonical LEZ v0.4.1 token program account ID.
        #[arg(long, env = "WLEZ_TOKEN_PROGRAM")]
        token_program: String,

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

        /// Token program ID (fetched from on-chain settings via `--rpc` if omitted).
        #[arg(long, env = "WLEZ_TOKEN_PROGRAM")]
        token_program: Option<String>,

        /// Also mark `--holding` as a signer so an uninitialized holding is opened automatically.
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

        /// Token program ID (fetched from on-chain settings via `--rpc` if omitted).
        #[arg(long, env = "WLEZ_TOKEN_PROGRAM")]
        token_program: Option<String>,
    },

    /// Read on-chain wLEZ status, vault LEZ balance, wLEZ total_supply, and backing invariant.
    Status {
        /// Optional user account to also query native LEZ and wLEZ holding balances.
        #[arg(long)]
        account: Option<String>,
    },

    /// Derive and display the deterministic PDAs for a deployed wLEZ program ID.
    Pdas,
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

fn parse_account_id(raw: &str) -> Result<AccountId, String> {
    let trimmed = raw.trim();
    let body = trimmed
        .strip_prefix("Public/")
        .or_else(|| trimmed.strip_prefix("public/"))
        .unwrap_or(trimmed);
    if body.len() == 64 && body.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes = hex::decode(body).map_err(|e| format!("invalid hex account id '{raw}': {e}"))?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| format!("account id '{raw}' must be 32 bytes"))?;
        return Ok(AccountId::new(arr));
    }
    body.parse::<AccountId>()
        .map_err(|e| format!("invalid account id '{raw}': {e}"))
}

fn require_program(cli: &Cli) -> Result<AccountId, String> {
    let raw = cli
        .program
        .as_deref()
        .ok_or_else(|| "--program <account-id> (or WLEZ_PROGRAM) is required".to_owned())?;
    parse_account_id(raw)
}

fn resolve_token_program(
    cli: &Cli,
    program: AccountId,
    explicit: Option<&str>,
) -> Result<AccountId, String> {
    if let Some(tp) = explicit {
        return parse_account_id(tp);
    }
    let rpc_url = cli.rpc.as_deref().ok_or_else(|| {
        "provide --token-program <id> (or --rpc <url> to read it from on-chain settings)".to_owned()
    })?;
    let settings = rpc::fetch_settings(rpc_url, program)?
        .ok_or_else(|| format!("wLEZ program {program} is not initialized yet (run create-token)"))?;
    Ok(settings.token_program)
}

fn emit_plan_or_submit(cli: &Cli, plan: &tx::TxPlan) -> Result<(), String> {
    if !cli.dry_run {
        if let Some(cmd) = cli.submit_cmd.as_deref() {
            let out = tx::submit_via_command(cmd, plan)?;
            if !out.is_empty() {
                println!("{out}");
            }
            return Ok(());
        }
    }
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(plan).map_err(|e| e.to_string())?
        );
    } else {
        println!("action:      {}", plan.action);
        if let Some(rpc) = &plan.rpc {
            println!("rpc:         {rpc}");
        }
        println!(
            "root actor:  ({}, {})",
            plan.root_account_id, plan.root_program_account_id
        );
        println!("signers:     {}", plan.signers.join(", "));
        println!("declared actors:");
        for a in &plan.declared_actors {
            let role = if a.signer { "Signer" } else { "None" };
            println!(
                "  - ({}, {}) [{}]",
                a.account_id, a.program_account_id, role
            );
        }
        println!("instruction: {}", plan.instruction_borsh_hex);
        if !cli.dry_run {
            println!(
                "note: pass --submit-cmd <cmd> (or WLEZ_SUBMIT_CMD) to submit this plan through a LEZ wallet"
            );
        }
    }
    Ok(())
}

fn run(cli: &Cli) -> Result<(), String> {
    match &cli.command {
        Command::Pdas => {
            let program = require_program(cli)?;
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
                println!("{}", serde_json::to_string_pretty(&out).unwrap());
            } else {
                println!("program:          {program}");
                println!("settings_pda:     {}", pdas.settings);
                println!("vault_pda:        {}", pdas.vault);
                println!("definition_pda:   {}", pdas.definition);
                println!("burn_holding_pda: {}", pdas.burn_holding);
            }
            Ok(())
        }
        Command::CreateToken {
            token_program,
            name,
        } => {
            let program = require_program(cli)?;
            let tp = parse_account_id(token_program)?;
            let plan = tx::plan_create_token(program, tp, name.clone(), cli.rpc.as_deref())?;
            emit_plan_or_submit(cli, &plan)
        }
        Command::Wrap {
            amount,
            from,
            holding,
            token_program,
            init_holding,
        } => {
            let program = require_program(cli)?;
            let tp = resolve_token_program(cli, program, token_program.as_deref())?;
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
                cli.rpc.as_deref(),
            )?;
            emit_plan_or_submit(cli, &plan)
        }
        Command::Unwrap {
            amount,
            from,
            to,
            token_program,
        } => {
            let program = require_program(cli)?;
            let tp = resolve_token_program(cli, program, token_program.as_deref())?;
            let from_id = parse_account_id(from)?;
            let to_id = match to.as_deref() {
                Some(t) => parse_account_id(t)?,
                None => from_id,
            };
            let plan = tx::plan_unwrap(program, tp, from_id, to_id, *amount, cli.rpc.as_deref())?;
            emit_plan_or_submit(cli, &plan)
        }
        Command::Status { account } => {
            let program = require_program(cli)?;
            let rpc_url = cli
                .rpc
                .as_deref()
                .ok_or_else(|| "--rpc <url> (or WLEZ_RPC) is required for status".to_owned())?;
            let pdas = Pdas::derive(&program);
            let settings = rpc::fetch_settings(rpc_url, program)?;
            let vault_native_lez = rpc::fetch_native_balance(rpc_url, pdas.vault)?;

            let (token_program, name, mint_authority, wlez_total_supply, burn_holding_balance, invariant_ok) =
                if let Some(ref s) = settings {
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
                let native_lez = rpc::fetch_native_balance(rpc_url, acct)?;
                let (wlez_balance, holding_definition) = if let Some(ref s) = settings {
                    match rpc::fetch_token_holding(rpc_url, s.token_program, acct)? {
                        Some(h) => (
                            (h.definition_id == s.definition).then_some(h.balance),
                            Some(h.definition_id.to_string()),
                        ),
                        None => (Some(0), None),
                    }
                } else {
                    (None, None)
                };
                Some(AccountStatus {
                    account: acct.to_string(),
                    native_lez,
                    wlez_balance,
                    holding_definition,
                })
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
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
            } else {
                println!("program:          {}", report.program);
                println!(
                    "status:           {}",
                    if report.initialized {
                        "initialized"
                    } else {
                        "uninitialized"
                    }
                );
                println!("settings_pda:     {}", report.settings_pda);
                println!("vault_pda:        {}", report.vault_pda);
                println!("definition_pda:   {}", report.definition_pda);
                println!("burn_holding_pda: {}", report.burn_holding_pda);
                if let Some(tp) = &report.token_program {
                    println!("token_program:    {tp}");
                }
                if let Some(n) = &report.name {
                    println!("token_name:       {n}");
                }
                if let Some(a) = &report.mint_authority {
                    println!("mint_authority:   {a}");
                }
                println!("vault_native_lez: {}", report.vault_native_lez);
                if let Some(sup) = report.wlez_total_supply {
                    println!("wlez_supply:      {sup}");
                }
                if let Some(bh) = report.burn_holding_balance {
                    println!("burn_holding_bal: {bh}");
                }
                if let Some(ok) = report.invariant_ok {
                    println!(
                        "invariant:        {}",
                        if ok {
                            "OK (vault_native_lez == wlez_supply)"
                        } else {
                            "MISMATCH"
                        }
                    );
                }
                if let Some(a) = &report.account {
                    println!("account:          {}", a.account);
                    println!("  native_lez:     {}", a.native_lez);
                    if let Some(wb) = a.wlez_balance {
                        println!("  wlez_balance:   {wb}");
                    } else if let Some(def) = &a.holding_definition {
                        println!("  holding:        different token ({def})");
                    }
                }
            }
            Ok(())
        }
    }
}

fn main() {
    let cli = Cli::parse();
    if let Err(err) = run(&cli) {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_base58_prefixed_and_hex_account_ids() {
        let id = AccountId::new([0x42; 32]);
        let b58 = id.to_string();
        let hex_str = hex::encode(id.value());

        assert_eq!(parse_account_id(&b58).unwrap(), id);
        assert_eq!(parse_account_id(&format!("Public/{b58}")).unwrap(), id);
        assert_eq!(parse_account_id(&hex_str).unwrap(), id);
        assert!(parse_account_id("not-an-account").is_err());
    }
}
