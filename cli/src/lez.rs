//! Real LEZ v0.4.1 wallet client (`WalletCore`) for signing, simulating (`--dry-run`), and
//! submitting wLEZ transactions, modelled on `reference/vest-sdk/src/lez.rs`.
//!
//! Security properties:
//! - Opens the LEZ v0.4.1 wallet using `LEE_WALLET_PASSWORD` (or `wallet::utils::read_password`
//!   on an interactive terminal); never prints keys, seeds, or passwords.
//! - Passes any pinned `zone_id` into `WalletConfigOverrides.zone_id` for zone-bound signing
//!   and verifies `getZoneId` on the sequencer before signing (`verify_zone`).
//! - Never broadcasts during `--dry-run`: runs `WalletCore` with `set_dry_run(true)` to obtain
//!   a live `DryRunReport` (fee estimate, reserve, payer, revert check) and stops.
//! - On broadcast (`--yes`), waits for block inclusion via `poll_transaction`, fetches the block,
//!   checks `block.body.is_reverted`, and records `LastTx`.

use std::path::{Path, PathBuf};

use lee::privacy_preserving_transaction::circuit::ProgramCatalog;
use lee::program::Program;
use lee_core::account::AccountId;
use sequencer_service_rpc::SequencerClient;
use serde::Serialize;
use wallet::{
    config::{SequencerConnectionData, WalletConfigOverrides},
    program_facades::program_loader::ProgramLoader,
    utils::read_password,
    AccountIdentity, AccountMention, AsyncDelivery, DryRunReport, ExecutionFailureKind, WalletCore,
};

use crate::rpc;
use crate::tx::TxPlan;

/// Blocks polled and retry budget while waiting for inclusion (public testnet makes ~1 block/min).
pub const SEQ_TX_POLL_MAX_BLOCKS: usize = 15;
pub const SEQ_POLL_MAX_RETRIES: u64 = 15;

/// `program_loader_core::MAX_SEGMENT_DATA_LEN` in LEZ v0.4.1 (96 KiB per segment).
const MAX_SEGMENT_DATA_LEN: usize = 96 * 1024;

/// Metadata of the last applied transaction.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LastTx {
    pub hash: String,
    pub block: u64,
    pub timestamp: u64,
}

/// Fee and execution simulation summary produced by a `--dry-run`.
#[derive(Debug, Clone, Serialize)]
pub struct FeeEstimate {
    pub payer: String,
    pub fee_at_head: u128,
    pub reserve_at_head: u128,
    pub payer_balance: Option<u128>,
    pub revert_reason: Option<String>,
    pub report: String,
}

/// Offline RISC Zero guest image ID (hex) and program-loader segment count (96 KiB each).
pub fn image_id(elf: &[u8]) -> Result<(String, usize), String> {
    let id = risc0_binfmt::compute_image_id(elf).map_err(|e| e.to_string())?;
    let user_elf_len = risc0_binfmt::ProgramBinary::decode(elf)
        .map_err(|e| e.to_string())?
        .user_elf
        .len();
    Ok((id.to_string(), user_elf_len.div_ceil(MAX_SEGMENT_DATA_LEN)))
}

enum SendOutcome {
    Applied(LastTx),
    DryRun(Box<DryRunReport>),
}

/// LEZ v0.4.1 wallet client wrapping `WalletCore<SequencerClient>`.
pub struct LezClient {
    runtime: tokio::runtime::Runtime,
    wallet_config: PathBuf,
    wallet_storage: PathBuf,
    password: String,
    sequencer: url::Url,
    zone_id: Option<[u8; 32]>,
    gas_limit: Option<u64>,
    last: Option<LastTx>,
}

impl LezClient {
    /// Open an existing LEZ v0.4.1 wallet at `wallet_dir` targeting `sequencer_url`.
    ///
    /// Reads the wallet password from `LEE_WALLET_PASSWORD` (via `wallet::PASSWORD_ENV_VAR`), or
    /// prompts on an interactive terminal if the wallet is encrypted. Refuses to hang if
    /// encrypted with no password in non-interactive mode.
    pub fn open(
        sequencer_url: &str,
        wallet_dir: &Path,
        zone_id: Option<[u8; 32]>,
        gas_limit: Option<u64>,
    ) -> Result<Self, String> {
        let sequencer = url::Url::parse(sequencer_url)
            .map_err(|e| format!("invalid RPC URL '{sequencer_url}': {e}"))?;
        if !matches!(sequencer.scheme(), "http" | "https") {
            return Err(format!(
                "RPC URL '{sequencer_url}' must use http:// or https://"
            ));
        }

        let wallet_storage = wallet_dir.join("storage.json");
        if !wallet_storage.exists() {
            return Err(format!(
                "no LEZ wallet at {} (missing storage.json)",
                wallet_dir.display()
            ));
        }

        let encrypted = wallet::storage::Storage::is_encrypted(&wallet_storage)
            .map_err(|e| format!("check wallet encryption: {e}"))?;
        let has_env_password = std::env::var(wallet::PASSWORD_ENV_VAR)
            .map(|p| !p.is_empty())
            .unwrap_or(false);
        if encrypted && !has_env_password && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            return Err(format!(
                "wallet at {} is encrypted: set {} in the environment",
                wallet_dir.display(),
                wallet::PASSWORD_ENV_VAR
            ));
        }
        let password = read_password(&wallet_storage)
            .map_err(|e| format!("read wallet password: {e}"))?
            .to_string();

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("tokio runtime: {e}"))?;

        Ok(Self {
            runtime,
            wallet_config: wallet_dir.join("wallet_config.json"),
            wallet_storage,
            password,
            sequencer,
            zone_id,
            gas_limit,
            last: None,
        })
    }

    pub fn last_tx(&self) -> Option<&LastTx> {
        self.last.as_ref()
    }

    /// Verify that the sequencer's `getZoneId` matches the pinned `zone_id` (when set).
    pub fn verify_zone(&self) -> Result<(), String> {
        if let Some(expected) = self.zone_id {
            let served = rpc::fetch_zone_id(self.sequencer.as_str())?;
            if served != expected {
                return Err(format!(
                    "{} serves zone {}, not {}: refusing to sign on the wrong zone",
                    self.sequencer,
                    hex::encode(served),
                    hex::encode(expected)
                ));
            }
        }
        Ok(())
    }

    fn open_wallet(&self, dry_run: bool) -> Result<WalletCore<SequencerClient>, String> {
        let overrides = WalletConfigOverrides {
            sequencer: Some(SequencerConnectionData {
                sequencer_addr: self.sequencer.clone(),
                basic_auth: None,
            }),
            zone_id: Some(self.zone_id.map(sequencer_service_protocol::ZoneId)),
            gas_limit: self.gas_limit,
            seq_tx_poll_max_blocks: Some(SEQ_TX_POLL_MAX_BLOCKS),
            seq_poll_max_retries: Some(SEQ_POLL_MAX_RETRIES),
            ..WalletConfigOverrides::default()
        };
        let mut wallet = WalletCore::new_update_chain(
            self.wallet_config.clone(),
            self.wallet_storage.clone(),
            Some(overrides),
            &self.password,
        )
        .map_err(|e| format!("open wallet: {e}"))?;
        wallet.set_dry_run(dry_run);
        Ok(wallet)
    }

    /// Simulate `plan` using `WalletCore` with `dry_run = true`. Never broadcasts.
    pub fn dry_run_tx(&self, plan: &TxPlan) -> Result<FeeEstimate, String> {
        match self
            .runtime
            .block_on(self.execute_plan(plan, true))?
        {
            SendOutcome::DryRun(report) => Ok(self.extract_fee_estimate(&report)),
            SendOutcome::Applied(_) => {
                Err("internal error: dry run unexpectedly reported an applied transaction".into())
            }
        }
    }

    /// Sign, broadcast, and wait for block inclusion of `plan`. Verifies the tx did not revert.
    pub fn send_tx(&mut self, plan: &TxPlan) -> Result<LastTx, String> {
        match self
            .runtime
            .block_on(self.execute_plan(plan, false))?
        {
            SendOutcome::Applied(tx) => {
                self.last = Some(tx.clone());
                Ok(tx)
            }
            SendOutcome::DryRun(_) => {
                Err("internal error: broadcast unexpectedly returned a dry-run report".into())
            }
        }
    }

    fn extract_fee_estimate(&self, report: &DryRunReport) -> FeeEstimate {
        let report_text = format!("{report}");
        match report {
            DryRunReport::Public {
                fee,
                fee_at_head,
                reserve_at_head,
                revert_reason,
                ..
            } => {
                let payer_balance =
                    rpc::fetch_native_balance(self.sequencer.as_str(), fee.payer).ok();
                FeeEstimate {
                    payer: fee.payer.to_string(),
                    fee_at_head: *fee_at_head,
                    reserve_at_head: *reserve_at_head,
                    payer_balance,
                    revert_reason: revert_reason.clone(),
                    report: report_text,
                }
            }
            DryRunReport::Private {
                fee, fee_at_head, ..
            } => {
                let payer_balance =
                    rpc::fetch_native_balance(self.sequencer.as_str(), fee.payer).ok();
                FeeEstimate {
                    payer: fee.payer.to_string(),
                    fee_at_head: *fee_at_head,
                    reserve_at_head: fee.reserve,
                    payer_balance,
                    revert_reason: None,
                    report: report_text,
                }
            }
        }
    }

    async fn load_catalog(
        wallet: &WalletCore<SequencerClient>,
        programs: &[AccountId],
    ) -> Result<ProgramCatalog, String> {
        let mut entries: Vec<(AccountId, Program)> = Vec::with_capacity(programs.len());
        for program in programs {
            if entries.iter().any(|(id, _)| id == program) {
                continue;
            }
            let deployed = ProgramLoader(wallet)
                .program(*program)
                .await
                .map_err(|e| format!("fetch deployed program {program}: {e}"))?
                .ok_or_else(|| format!("program {program} is not deployed on chain"))?;
            entries.push((*program, deployed));
        }
        Ok(entries.into_iter().collect())
    }

    fn build_mentions(
        wallet: &WalletCore<SequencerClient>,
        plan: &TxPlan,
    ) -> Result<Vec<AccountMention>, String> {
        let mut accounts = Vec::with_capacity(plan.declared_actors.len());
        for actor in &plan.declared_actors {
            if wallet.resolve_private_account(actor.account).is_some() {
                return Err(format!(
                    "account {} is a private account; wLEZ requires public accounts",
                    actor.account
                ));
            }
            let identity = if actor.signer {
                if wallet.get_account_initial_key(actor.account).is_none() {
                    return Err(format!(
                        "signer account {} is not in this wallet (cannot sign)",
                        actor.account
                    ));
                }
                AccountIdentity::Public(actor.account)
            } else {
                AccountIdentity::PublicNoSign(actor.account)
            };
            accounts.push(identity.select_program_actor_state(actor.program));
        }
        dedup_mentions(&mut accounts);
        let root_is_first = accounts.first().is_some_and(|m| {
            m.identity.account_id() == plan.root.account_id
                && m.program_account_id == plan.root.program_account_id
        });
        if !root_is_first {
            return Err("internal error: root actor must be first in declared actors".to_owned());
        }
        Ok(accounts)
    }

    async fn execute_plan(&self, plan: &TxPlan, dry_run: bool) -> Result<SendOutcome, String> {
        self.verify_zone()?;
        let mut wallet = self.open_wallet(dry_run)?;
        let accounts = Self::build_mentions(&wallet, plan)?;
        let catalog = Self::load_catalog(&wallet, &[plan.program, plan.token_program]).await?;

        let sent = wallet
            .send_tx_with_pre_check(
                accounts,
                0,
                plan.instruction_bytes.clone(),
                &catalog,
                None,
                AsyncDelivery::default(),
                None,
                |_| Ok(()),
            )
            .await;

        let hash = match sent {
            Err(ExecutionFailureKind::DryRun(report)) => return Ok(SendOutcome::DryRun(report)),
            Err(err) => return Err(format!("transaction failed: {err}")),
            Ok((hash, _)) => hash,
        };

        let (_transaction, block_id) = wallet
            .poll_transaction(hash)
            .await
            .map_err(|e| format!("tx {hash} not included: {e}"))?;
        let block = wallet
            .get_block(block_id)
            .await
            .map_err(|e| format!("fetch block {block_id}: {e}"))?
            .ok_or_else(|| format!("block {block_id} missing after tx {hash}"))?;
        let position = block
            .body
            .transactions
            .iter()
            .position(|t| t.hash() == hash);
        if position.is_some_and(|p| block.body.is_reverted(p)) {
            return Err(format!(
                "transaction {hash} was included in block {} but reverted",
                block.header.block_id
            ));
        }

        Ok(SendOutcome::Applied(LastTx {
            hash: hash.to_string(),
            block: block.header.block_id,
            timestamp: block.header.timestamp,
        }))
    }
}

/// Pass through to the embedded LEZ v0.4.1 wallet CLI (`account`, `auth-transfer`,
/// `program-loader deploy`, etc.), pinned to `wallet_dir`, `sequencer`, and optional `zone_id`.
pub fn wallet_cli(
    sequencer: &str,
    wallet_dir: &Path,
    zone_id: Option<[u8; 32]>,
    args: Vec<String>,
) -> Result<(), String> {
    use clap::Parser as _;
    use wallet::cli::{execute_subcommand, Args};

    if let Some(expected) = zone_id {
        let served = rpc::fetch_zone_id(sequencer)?;
        if served != expected {
            return Err(format!(
                "{sequencer} serves zone {}, not {}: refusing to run on the wrong zone",
                hex::encode(served),
                hex::encode(expected)
            ));
        }
    }

    let sequencer_url =
        url::Url::parse(sequencer).map_err(|e| format!("invalid RPC URL '{sequencer}': {e}"))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;

    let config_path = wallet_dir.join("wallet_config.json");
    let storage_path = wallet_dir.join("storage.json");

    runtime.block_on(async move {
        let overrides = WalletConfigOverrides {
            sequencer: Some(SequencerConnectionData {
                sequencer_addr: sequencer_url,
                basic_auth: None,
            }),
            zone_id: Some(zone_id.map(sequencer_service_protocol::ZoneId)),
            seq_tx_poll_max_blocks: Some(SEQ_TX_POLL_MAX_BLOCKS),
            seq_poll_max_retries: Some(SEQ_POLL_MAX_RETRIES),
            ..WalletConfigOverrides::default()
        };
        let Args {
            command,
            dry_run,
            allow_revert,
            gas_limit,
            max_fee,
            tip,
            fee_headroom,
            fee_payer,
            refund_to,
            ..
        } = Args::parse_from(std::iter::once("wlez wallet".to_owned()).chain(args));

        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let command = command.ok_or_else(|| "give a wallet subcommand".to_owned())?;
        let mut wallet = if storage_path.exists() {
            let encrypted = wallet::storage::Storage::is_encrypted(&storage_path)
                .map_err(|e| e.to_string())?;
            let has_env = std::env::var(wallet::PASSWORD_ENV_VAR)
                .map(|p| !p.is_empty())
                .unwrap_or(false);
            if encrypted && !has_env && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                return Err(format!(
                    "wallet at {} is encrypted: set {}",
                    wallet_dir.display(),
                    wallet::PASSWORD_ENV_VAR
                ));
            }
            let password = read_password(&storage_path).map_err(|e| e.to_string())?;
            WalletCore::new_update_chain(config_path, storage_path, Some(overrides), &password)
                .map_err(|e| e.to_string())?
        } else {
            let password = std::env::var(wallet::PASSWORD_ENV_VAR).unwrap_or_default();
            let (mut wallet, _mnemonic) = WalletCore::new_init_storage(
                config_path,
                storage_path,
                Some(overrides),
                &password,
            )
            .map_err(|e| e.to_string())?;
            wallet.start_at_chain_tip().await.ok();
            wallet.store_persistent_data().map_err(|e| e.to_string())?;
            println!("created a new wallet (recovery phrase not shown)");
            wallet
        };
        wallet.set_dry_run(dry_run);
        wallet.set_allow_revert(allow_revert);
        wallet.set_fee_params(wallet::FeeParams {
            gas_limit,
            max_fee,
            tip,
            headroom_blocks: fee_headroom,
            payer: fee_payer,
            refund_to,
        });
        match execute_subcommand(&mut wallet, command).await {
            Err(error) => match error.root_cause().downcast_ref() {
                Some(ExecutionFailureKind::DryRun(report)) => {
                    println!("{report}");
                    Ok(())
                }
                _ => Err(format!("{error:#}")),
            },
            Ok(_) => Ok(()),
        }
    })
}

/// Keep the first mention of each `(account_id, program_account_id)` pair.
fn dedup_mentions(accounts: &mut Vec<AccountMention>) {
    let mut seen = Vec::new();
    accounts.retain(|m| {
        let key = (m.identity.account_id(), m.program_account_id);
        if seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
}
