//! Transaction planning and submission seam for `wlez` CLI commands.
//!
//! Builds the exact LEZ v0.4.1 public transaction descriptor (root actor, declared public
//! actors with signer marks, and Borsh-encoded `wlez_core::Instruction`). Submission delegates
//! to `--submit-cmd` / `WLEZ_SUBMIT_CMD` when configured, or prints the signed-ready plan for
//! `--dry-run`.

use std::io::Write;
use std::process::{Command, Stdio};

use lee_core::account::{AccountId, Actor};
use serde::{Deserialize, Serialize};
use wlez_core::{
    create_token_actors, unwrap_actors, validate_create_token, validate_unwrap, validate_wrap,
    wrap_actors, Instruction, Pdas, Settings, STATE_VERSION,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredActorPlan {
    pub account_id: String,
    pub program_account_id: String,
    pub signer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxPlan {
    pub action: String,
    pub rpc: Option<String>,
    pub root_account_id: String,
    pub root_program_account_id: String,
    pub signers: Vec<String>,
    pub declared_actors: Vec<DeclaredActorPlan>,
    pub instruction_borsh_hex: String,
}

impl TxPlan {
    fn new(
        action: &str,
        rpc: Option<&str>,
        root: Actor,
        declared: &[Actor],
        signers: &[AccountId],
        instruction: &Instruction,
    ) -> Self {
        let bytes = borsh::to_vec(instruction).expect("instruction encodes to borsh");
        let declared_actors = declared
            .iter()
            .map(|actor| DeclaredActorPlan {
                account_id: actor.account_id.to_string(),
                program_account_id: actor.program_account_id.to_string(),
                signer: signers.contains(&actor.account_id),
            })
            .collect();
        Self {
            action: action.to_owned(),
            rpc: rpc.map(str::to_owned),
            root_account_id: root.account_id.to_string(),
            root_program_account_id: root.program_account_id.to_string(),
            signers: signers.iter().map(ToString::to_string).collect(),
            declared_actors,
            instruction_borsh_hex: hex::encode(bytes),
        }
    }
}

pub fn plan_create_token(
    program: AccountId,
    token_program: AccountId,
    name: String,
    rpc: Option<&str>,
) -> Result<TxPlan, String> {
    validate_create_token(program, token_program, &name).map_err(|e| e.to_string())?;
    let declared = create_token_actors(program, token_program);
    let instruction = Instruction::CreateToken {
        token_program,
        name,
    };
    Ok(TxPlan::new(
        "create-token",
        rpc,
        Actor::new(program, program),
        &declared,
        &[program],
        &instruction,
    ))
}

pub fn plan_wrap(
    program: AccountId,
    token_program: AccountId,
    from: AccountId,
    to_holding: AccountId,
    amount: u128,
    sign_holding: bool,
    rpc: Option<&str>,
) -> Result<TxPlan, String> {
    let pdas = Pdas::derive(&program);
    let settings = Settings {
        version: STATE_VERSION,
        token_program,
        definition: pdas.definition,
        name: String::new(),
    };
    validate_wrap(program, &settings, from, to_holding, amount).map_err(|e| e.to_string())?;
    let declared = wrap_actors(program, token_program, from, to_holding);
    let mut signers = vec![from];
    if sign_holding && to_holding != from {
        signers.push(to_holding);
    }
    let instruction = Instruction::Wrap {
        from,
        to_holding,
        amount,
    };
    Ok(TxPlan::new(
        "wrap",
        rpc,
        Actor::new(pdas.settings, program),
        &declared,
        &signers,
        &instruction,
    ))
}

pub fn plan_unwrap(
    program: AccountId,
    token_program: AccountId,
    from_holding: AccountId,
    to: AccountId,
    amount: u128,
    rpc: Option<&str>,
) -> Result<TxPlan, String> {
    let pdas = Pdas::derive(&program);
    let settings = Settings {
        version: STATE_VERSION,
        token_program,
        definition: pdas.definition,
        name: String::new(),
    };
    validate_unwrap(program, &settings, from_holding, to, amount).map_err(|e| e.to_string())?;
    let declared = unwrap_actors(program, token_program, from_holding, to);
    let instruction = Instruction::Unwrap {
        from_holding,
        to,
        amount,
    };
    Ok(TxPlan::new(
        "unwrap",
        rpc,
        Actor::new(pdas.settings, program),
        &declared,
        &[from_holding],
        &instruction,
    ))
}

/// Submits a `TxPlan` through an external wallet/submitter command reading JSON on stdin.
pub fn submit_via_command(cmd: &str, plan: &TxPlan) -> Result<String, String> {
    let payload = serde_json::to_vec(plan).map_err(|e| format!("encode tx plan: {e}"))?;
    let mut child = Command::new("sh")
        .args(["-c", cmd])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn submit command: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&payload)
            .map_err(|e| format!("write tx plan to submit command: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("wait for submit command: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "submit command failed ({}): {}{}",
            output.status,
            stderr.trim(),
            if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                ""
            }
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wlez_core::DEFAULT_TOKEN_NAME;

    const PROGRAM: AccountId = AccountId::new([0x11; 32]);
    const TOKEN: AccountId = AccountId::new([0x22; 32]);
    const ALICE: AccountId = AccountId::new([0x33; 32]);
    const BOB: AccountId = AccountId::new([0x44; 32]);

    #[test]
    fn plans_round_trip_borsh_instruction_and_reject_invalid_inputs() {
        let ct = plan_create_token(PROGRAM, TOKEN, DEFAULT_TOKEN_NAME.to_owned(), None).unwrap();
        let decoded: Instruction =
            borsh::from_slice(&hex::decode(&ct.instruction_borsh_hex).unwrap()).unwrap();
        assert_eq!(
            decoded,
            Instruction::CreateToken {
                token_program: TOKEN,
                name: DEFAULT_TOKEN_NAME.to_owned(),
            }
        );
        assert_eq!(ct.declared_actors.len(), 6);

        let w = plan_wrap(PROGRAM, TOKEN, ALICE, ALICE, 500, false, None).unwrap();
        let decoded: Instruction =
            borsh::from_slice(&hex::decode(&w.instruction_borsh_hex).unwrap()).unwrap();
        assert_eq!(
            decoded,
            Instruction::Wrap {
                from: ALICE,
                to_holding: ALICE,
                amount: 500,
            }
        );
        assert_eq!(w.declared_actors.len(), 5);

        let u = plan_unwrap(PROGRAM, TOKEN, ALICE, BOB, 250, None).unwrap();
        let decoded: Instruction =
            borsh::from_slice(&hex::decode(&u.instruction_borsh_hex).unwrap()).unwrap();
        assert_eq!(
            decoded,
            Instruction::Unwrap {
                from_holding: ALICE,
                to: BOB,
                amount: 250,
            }
        );
        assert_eq!(u.declared_actors.len(), 6);

        // Zero wrap and unwrap-to-vault are rejected client-side too.
        assert!(plan_wrap(PROGRAM, TOKEN, ALICE, ALICE, 0, false, None).is_err());
        let vault = wlez_core::vault_address(&PROGRAM);
        assert!(plan_unwrap(PROGRAM, TOKEN, ALICE, vault, 10, None).is_err());
    }
}
