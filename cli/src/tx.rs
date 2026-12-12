//! Verified transaction plan builder for `wlez` CLI commands.
//!
//! Builds the exact LEZ v0.4.1 public transaction descriptor (root actor, declared public
//! actors with signer marks, and Borsh-encoded `wlez_core::Instruction`) consumed both by
//! `--dry-run` previews and by `crate::lez::LezClient` for real signing and submission.

use lee_core::account::{AccountId, Actor};
use serde::Serialize;
use wlez_core::{
    create_token_actors, unwrap_actors, validate_create_token, validate_unwrap, validate_wrap,
    wrap_actors, Instruction, Pdas, Settings, STATE_VERSION,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeclaredActorPlan {
    pub account_id: String,
    pub program_account_id: String,
    pub signer: bool,
    #[serde(skip)]
    pub account: AccountId,
    #[serde(skip)]
    pub program: AccountId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TxPlan {
    pub action: String,
    pub rpc: Option<String>,
    pub zone_id: Option<String>,
    pub program_id: String,
    pub token_program_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_name: Option<String>,
    pub root_account_id: String,
    pub root_program_account_id: String,
    pub signers: Vec<String>,
    pub declared_actors: Vec<DeclaredActorPlan>,
    pub instruction_borsh_hex: String,
    #[serde(skip)]
    pub root: Actor,
    #[serde(skip)]
    pub program: AccountId,
    #[serde(skip)]
    pub token_program: AccountId,
    #[serde(skip)]
    pub instruction_bytes: Vec<u8>,
}

impl TxPlan {
    #[allow(clippy::too_many_arguments)]
    fn new(
        action: &str,
        rpc: Option<&str>,
        zone_id: Option<[u8; 32]>,
        program: AccountId,
        token_program: AccountId,
        amount: Option<u128>,
        from: Option<AccountId>,
        to: Option<AccountId>,
        token_name: Option<String>,
        root: Actor,
        declared: &[Actor],
        signers: &[AccountId],
        instruction: &Instruction,
    ) -> Self {
        let instruction_bytes = borsh::to_vec(instruction).expect("instruction encodes to borsh");
        let declared_actors = declared
            .iter()
            .map(|actor| DeclaredActorPlan {
                account_id: actor.account_id.to_string(),
                program_account_id: actor.program_account_id.to_string(),
                signer: signers.contains(&actor.account_id),
                account: actor.account_id,
                program: actor.program_account_id,
            })
            .collect();
        Self {
            action: action.to_owned(),
            rpc: rpc.map(str::to_owned),
            zone_id: zone_id.map(hex::encode),
            program_id: program.to_string(),
            token_program_id: token_program.to_string(),
            amount,
            from: from.map(|a| a.to_string()),
            to: to.map(|a| a.to_string()),
            token_name,
            root_account_id: root.account_id.to_string(),
            root_program_account_id: root.program_account_id.to_string(),
            signers: signers.iter().map(ToString::to_string).collect(),
            declared_actors,
            instruction_borsh_hex: hex::encode(&instruction_bytes),
            root,
            program,
            token_program,
            instruction_bytes,
        }
    }
}

pub fn plan_create_token(
    program: AccountId,
    token_program: AccountId,
    name: String,
    rpc: Option<&str>,
    zone_id: Option<[u8; 32]>,
) -> Result<TxPlan, String> {
    validate_create_token(program, token_program, &name).map_err(|e| e.to_string())?;
    let declared = create_token_actors(program, token_program);
    let instruction = Instruction::CreateToken {
        token_program,
        name: name.clone(),
    };
    Ok(TxPlan::new(
        "create-token",
        rpc,
        zone_id,
        program,
        token_program,
        None,
        Some(program),
        None,
        Some(name),
        Actor::new(program, program),
        &declared,
        &[program],
        &instruction,
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn plan_wrap(
    program: AccountId,
    token_program: AccountId,
    from: AccountId,
    to_holding: AccountId,
    amount: u128,
    sign_holding: bool,
    rpc: Option<&str>,
    zone_id: Option<[u8; 32]>,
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
        zone_id,
        program,
        token_program,
        Some(amount),
        Some(from),
        Some(to_holding),
        None,
        Actor::new(pdas.settings, program),
        &declared,
        &signers,
        &instruction,
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn plan_unwrap(
    program: AccountId,
    token_program: AccountId,
    from_holding: AccountId,
    to: AccountId,
    amount: u128,
    signer_override: Option<AccountId>,
    rpc: Option<&str>,
    zone_id: Option<[u8; 32]>,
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
    let signer = signer_override.unwrap_or(from_holding);
    let instruction = Instruction::Unwrap {
        from_holding,
        to,
        amount,
    };
    Ok(TxPlan::new(
        "unwrap",
        rpc,
        zone_id,
        program,
        token_program,
        Some(amount),
        Some(from_holding),
        Some(to),
        None,
        Actor::new(pdas.settings, program),
        &declared,
        &[signer],
        &instruction,
    ))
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
        let ct = plan_create_token(
            PROGRAM,
            TOKEN,
            DEFAULT_TOKEN_NAME.to_owned(),
            None,
            Some([0xaa; 32]),
        )
        .unwrap();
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
        assert_eq!(ct.zone_id.as_deref(), Some("aa".repeat(32).as_str()));
        assert_eq!(ct.token_name.as_deref(), Some(DEFAULT_TOKEN_NAME));

        let w = plan_wrap(PROGRAM, TOKEN, ALICE, ALICE, 500, false, None, None).unwrap();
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
        assert_eq!(w.amount, Some(500));

        let u = plan_unwrap(PROGRAM, TOKEN, ALICE, BOB, 250, None, None, None).unwrap();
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
        assert_eq!(u.amount, Some(250));
        assert_eq!(u.signers, vec![ALICE.to_string()]);

        // Signer override marks Bob instead of Alice (for negative on-chain tests).
        let u_bad = plan_unwrap(PROGRAM, TOKEN, ALICE, BOB, 250, Some(BOB), None, None).unwrap();
        assert_eq!(u_bad.signers, vec![BOB.to_string()]);
        assert!(!u_bad.declared_actors[1].signer);
        assert!(u_bad.declared_actors[5].signer);

        // Zero wrap and unwrap-to-vault are rejected client-side too.
        assert!(plan_wrap(PROGRAM, TOKEN, ALICE, ALICE, 0, false, None, None).is_err());
        let vault = wlez_core::vault_address(&PROGRAM);
        assert!(plan_unwrap(PROGRAM, TOKEN, ALICE, vault, 10, None, None, None).is_err());
    }
}
