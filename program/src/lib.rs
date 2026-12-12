//! Wrapped LEZ (wLEZ) guest logic for LEZ v0.4.1.
//!
//! Backs a fungible token on Logos's token program 1:1 with native LEZ held in this
//! program's custody vault PDA (`vault_address`). See `neon-job/DESIGN.md` for the full
//! actor-model proof of atomicity.

use lee_core::{
    account::{AccountId, Actor},
    native_token,
    program::{ReceiveInput, Response, StateReply, SyncMessage},
};
use token_core::{Message as TokenMessage, TokenState};
pub use wlez_core as core;
use wlez_core::{
    burn_holding_seed, definition_seed,
    event::{TokenCreated, Unwrapped, WlezEvent as _, Wrapped},
    settings_seed, validate_create_token, validate_unwrap, validate_wrap, vault_seed, Instruction,
    Internal, Pdas, Settings, WlezState, STATE_VERSION,
};

/// Guest entry point (`lee_core::actor_entrypoint!(raw wlez_program::handle)`).
pub fn handle(input: &ReceiveInput) -> Response {
    if input.from_own_program() {
        return on_internal(input);
    }

    let program = input.receiver.program_account_id;
    let pdas = Pdas::derive(&program);

    // Authenticated read-state replies from the native vault or the pinned token program
    // during `Wrap`: read-only checks that force promotion of async credits and verify the
    // destination holds wLEZ.
    if input.receiver.account_id == pdas.settings {
        if let Some(WlezState::Settings(settings)) = WlezState::decode(&input.pre_state) {
            if input.from == Some(Actor::native_balance(pdas.vault)) {
                return on_vault_state_reply(input);
            }
            if input
                .from
                .is_some_and(|from| from.program_account_id == settings.token_program)
            {
                return on_holding_state_reply(input, &settings);
            }
        }
    }

    on_instruction(input)
}

fn on_instruction(input: &ReceiveInput) -> Response {
    let message: Instruction =
        borsh::from_slice(&input.message).expect("wlez: instruction must decode");
    match message {
        Instruction::CreateToken {
            token_program,
            name,
        } => create_token(input, token_program, name),
        Instruction::Wrap {
            from,
            to_holding,
            amount,
        } => wrap(input, from, to_holding, amount),
        Instruction::Unwrap {
            from_holding,
            to,
            amount,
        } => unwrap(input, from_holding, to, amount),
        Instruction::ReadState => read_state(input),
    }
}

fn create_token(input: &ReceiveInput, token_program: AccountId, name: String) -> Response {
    let program = input.receiver.program_account_id;
    assert!(
        input.receiver.account_id == program && input.is_authorized() && input.from.is_none(),
        "wlez: only the program header account may run CreateToken"
    );
    validate_create_token(program, token_program, &name).unwrap_or_else(|e| panic!("{e}"));

    let initial_holding = Actor::new(program, token_program);
    assert!(
        input.grants.contains(&initial_holding),
        "wlez: program header account must authorize its initial token holding"
    );

    let pdas = Pdas::derive(&program);
    Response::keep_state()
        .send(
            SyncMessage::new(
                Actor::new(pdas.settings, program),
                &Internal::InitSettings {
                    token_program,
                    definition: pdas.definition,
                    name: name.clone(),
                },
            )
            .with_pda_seeds([settings_seed()]),
        )
        .send(
            SyncMessage::new(Actor::new(pdas.vault, program), &Internal::InitVault)
                .with_pda_seeds([vault_seed()]),
        )
        .send(
            SyncMessage::new(
                Actor::new(pdas.definition, token_program),
                &TokenMessage::NewDefinition {
                    name,
                    total_supply: 0,
                    mint_authority: Some(pdas.definition),
                    holding: program,
                },
            )
            .with_pda_seeds([definition_seed()])
            .with_grants([initial_holding]),
        )
        .send(
            SyncMessage::new(
                Actor::new(pdas.burn_holding, token_program),
                &TokenMessage::InitializeHolding {
                    definition: pdas.definition,
                },
            )
            .with_pda_seeds([burn_holding_seed()]),
        )
}

fn wrap(input: &ReceiveInput, from: AccountId, to_holding: AccountId, amount: u128) -> Response {
    let settings = load_settings(input);
    let program = input.receiver.program_account_id;
    let pdas = Pdas::derive(&program);
    validate_wrap(program, &settings, from, to_holding, amount).unwrap_or_else(|e| panic!("{e}"));

    let from_native = Actor::native_balance(from);
    assert!(
        input.grants.contains(&from_native),
        "wlez: sender must authorize native LEZ transfer"
    );

    let holding_actor = Actor::new(to_holding, settings.token_program);
    let mut response = Response::keep_state();

    // If the holding's owner authorized it, auto-initialize (idempotent for existing wLEZ
    // holdings; panics if the account already holds a different token).
    if input.grants.contains(&holding_actor) {
        response = response.send(
            SyncMessage::new(
                holding_actor,
                &TokenMessage::InitializeHolding {
                    definition: settings.definition,
                },
            )
            .with_lent_grant(input),
        );
    }

    response
        // 1. Move native LEZ from `from` into `vault_pda`.
        .send(
            SyncMessage::new(
                from_native,
                &native_token::Message::Transfer {
                    to: pdas.vault,
                    amount,
                },
            )
            .with_lent_grant(input),
        )
        // 2. Mint `amount` wLEZ 1:1 into `to_holding`.
        .send(
            SyncMessage::new(
                Actor::new(settings.definition, settings.token_program),
                &TokenMessage::Mint {
                    definition: settings.definition,
                    to: to_holding,
                    amount,
                },
            )
            .with_pda_seeds([definition_seed()]),
        )
        // 3. Sync read on `vault_pda`: forces `(vault_pda, NATIVE)` into `public_context`,
        //    guaranteeing the native `Credit` settled in this transaction.
        .send_sync(
            Actor::native_balance(pdas.vault),
            &native_token::Message::ReadState,
        )
        // 4. Sync read on `to_holding`: forces promotion for public holdings and verifies the
        //    destination is an initialized wLEZ holding.
        .send_sync(holding_actor, &TokenMessage::ReadState)
        .event(
            Wrapped {
                from,
                to_holding,
                amount,
            }
            .to_program_event(),
        )
}

fn unwrap(input: &ReceiveInput, from_holding: AccountId, to: AccountId, amount: u128) -> Response {
    let settings = load_settings(input);
    let program = input.receiver.program_account_id;
    let pdas = Pdas::derive(&program);
    validate_unwrap(program, &settings, from_holding, to, amount)
        .unwrap_or_else(|e| panic!("{e}"));

    let holding_actor = Actor::new(from_holding, settings.token_program);
    assert!(
        input.grants.contains(&holding_actor),
        "wlez: holding owner must authorize unwrap"
    );

    Response::keep_state()
        // 1. Pull `amount` from `from_holding` into `burn_holding_pda`. Because Step 2 sends a
        //    sync message to `burn_holding_pda` (a public PDA), the async `IncreaseBalance`
        //    credit is promoted synchronously and verifies `definition_id == settings.definition`.
        .send(
            SyncMessage::new(
                holding_actor,
                &TokenMessage::Transfer {
                    to: pdas.burn_holding,
                    amount,
                },
            )
            .with_lent_grant(input),
        )
        // 2. Burn `amount` from `burn_holding_pda` (synchronously decrements `total_supply`).
        .send(
            SyncMessage::new(
                Actor::new(pdas.burn_holding, settings.token_program),
                &TokenMessage::Burn { amount },
            )
            .with_pda_seeds([burn_holding_seed()]),
        )
        // 3. Release `amount` native LEZ from `vault_pda` to `to`.
        .send(native_token::custody_transfer(
            pdas.vault,
            vault_seed(),
            to,
            amount,
        ))
        .event(
            Unwrapped {
                from_holding,
                to,
                amount,
            }
            .to_program_event(),
        )
}

fn read_state(input: &ReceiveInput) -> Response {
    let reader = input
        .from
        .expect("wlez: ReadState needs a sender to reply to");
    Response::keep_state().send_sync(reader, &StateReply::from(input))
}

fn on_internal(input: &ReceiveInput) -> Response {
    let program = input.receiver.program_account_id;
    let pdas = Pdas::derive(&program);
    let expected_from = Actor::new(program, program);
    let message: Internal =
        borsh::from_slice(&input.message).expect("wlez: internal message must decode");
    match message {
        Internal::InitSettings {
            token_program,
            definition,
            name,
        } => {
            assert_eq!(
                input.from,
                Some(expected_from),
                "wlez: InitSettings must come from the program header account"
            );
            assert_eq!(
                input.receiver.account_id, pdas.settings,
                "wlez: InitSettings target is not the settings PDA"
            );
            assert!(
                input.pre_state.is_empty(),
                "wlez: settings already initialized"
            );
            assert_eq!(
                definition, pdas.definition,
                "wlez: definition does not match definition PDA"
            );
            validate_create_token(program, token_program, &name).unwrap_or_else(|e| panic!("{e}"));
            let settings = Settings {
                version: STATE_VERSION,
                token_program,
                definition,
                name: name.clone(),
            };
            Response::set_state(WlezState::Settings(settings).encode()).event(
                TokenCreated {
                    settings: pdas.settings,
                    vault: pdas.vault,
                    definition: pdas.definition,
                    burn_holding: pdas.burn_holding,
                    token_program,
                    name,
                }
                .to_program_event(),
            )
        }
        Internal::InitVault => {
            assert_eq!(
                input.from,
                Some(expected_from),
                "wlez: InitVault must come from the program header account"
            );
            assert_eq!(
                input.receiver.account_id, pdas.vault,
                "wlez: InitVault target is not the vault PDA"
            );
            assert!(input.pre_state.is_empty(), "wlez: vault already initialized");
            Response::set_state(WlezState::Vault.encode())
        }
    }
}

fn on_vault_state_reply(input: &ReceiveInput) -> Response {
    let reply: StateReply =
        borsh::from_slice(&input.message).expect("wlez: vault state reply must decode");
    let balance = native_token::decode_balance(&reply.state)
        .expect("wlez: vault balance encoding must be canonical");
    assert!(balance > 0, "wlez: vault credit did not settle");
    Response::keep_state()
}

fn on_holding_state_reply(input: &ReceiveInput, settings: &Settings) -> Response {
    let reply: StateReply =
        borsh::from_slice(&input.message).expect("wlez: holding state reply must decode");
    let Some(TokenState::Holding(holding)) = TokenState::decode(&reply.state) else {
        panic!("wlez: destination must be an initialized wLEZ holding");
    };
    assert_eq!(
        holding.definition_id, settings.definition,
        "wlez: destination holds another token"
    );
    Response::keep_state()
}

fn load_settings(input: &ReceiveInput) -> Settings {
    let program = input.receiver.program_account_id;
    let pdas = Pdas::derive(&program);
    assert_eq!(
        input.receiver.account_id, pdas.settings,
        "wlez: call must be addressed to the settings PDA"
    );
    match WlezState::decode(&input.pre_state) {
        Some(WlezState::Settings(settings)) => {
            assert_eq!(settings.version, STATE_VERSION, "wlez: state version");
            settings
        }
        Some(WlezState::Vault) => panic!("wlez: unexpected vault state at settings PDA"),
        None => panic!("wlez: not initialized; run CreateToken first"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use borsh::BorshSerialize;
    use lee_core::{
        account::{AccountData, AccountId, Actor, ActorState},
        execution_state::{
            Authority, ExecutionEnvironment, ExecutionError, PublicExecutionContext,
            TransactionEntry, TransitionView, WholeExecution,
        },
        native_token::{self, NATIVE_TOKEN_PROGRAM_ID},
        program::{ProgramEvent, ReceiveInput, Transition},
        RootCall,
    };
    use token_core::{Message as TokenMessage, TokenState};
    use wlez_core::{
        check_backing_invariant, create_token_actors, unwrap_actors, wrap_actors, Instruction,
        Pdas, DEFAULT_TOKEN_NAME,
    };

    const WLEZ_PROGRAM: AccountId = AccountId::new([0xA1; 32]);
    const TOKEN_PROGRAM: AccountId = AccountId::new([0xB2; 32]);
    const ALICE: AccountId = AccountId::new([0x01; 32]);
    const BOB: AccountId = AccountId::new([0x02; 32]);
    const CHARLIE: AccountId = AccountId::new([0x03; 32]);
    const ALICE_WLEZ_HOLDING: AccountId = AccountId::new([0x11; 32]);
    const JEF_DEF: AccountId = AccountId::new([0x77; 32]);
    const JEF_HOLDER: AccountId = AccountId::new([0x78; 32]);

    #[derive(Debug)]
    enum SimError {
        Exec(ExecutionError),
        Native(native_token::TransferError),
        Panic(String),
    }

    impl From<ExecutionError> for SimError {
        fn from(e: ExecutionError) -> Self {
            Self::Exec(e)
        }
    }

    fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
        if let Some(s) = payload.downcast_ref::<&str>() {
            (*s).to_owned()
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.clone()
        } else {
            "unknown panic".to_owned()
        }
    }

    struct SimEnv<'a> {
        accounts: &'a BTreeMap<AccountId, AccountData>,
    }

    impl ExecutionEnvironment for SimEnv<'_> {
        type Error = SimError;

        fn handle_message(
            &mut self,
            input: &ReceiveInput,
            _view: &TransitionView<'_>,
        ) -> Result<Transition, Self::Error> {
            let program = input.receiver.program_account_id;
            if program == NATIVE_TOKEN_PROGRAM_ID {
                return native_token::handle_message(input).map_err(SimError::Native);
            }
            let cloned = input.clone();
            let result = if program == WLEZ_PROGRAM {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::handle(&cloned)))
            } else if program == TOKEN_PROGRAM {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    token_program::handle_message(&cloned)
                }))
            } else {
                panic!("unexpected program {program:?}");
            };
            match result {
                Ok(response) => Ok(response.into_transition(input.clone())),
                Err(payload) => Err(SimError::Panic(panic_message(payload))),
            }
        }

        fn public_actor_state(&mut self, actor: Actor) -> Result<ActorState, Self::Error> {
            Ok(self
                .accounts
                .get(&actor.account_id)
                .map(|data| data.actor_state(actor.program_account_id).clone())
                .unwrap_or_else(ActorState::empty))
        }

        fn admits(&mut self, account_id: AccountId) -> Result<bool, Self::Error> {
            Ok(self.accounts.contains_key(&account_id))
        }
    }

    struct SimChain {
        accounts: BTreeMap<AccountId, AccountData>,
        pdas: Pdas,
    }

    impl SimChain {
        fn new() -> Self {
            let mut accounts = BTreeMap::new();
            // Admit program header and users with initial native LEZ balances.
            accounts.insert(WLEZ_PROGRAM, AccountData::default());
            for (who, balance) in [
                (ALICE, 10_000u128),
                (BOB, 20_000u128),
                (CHARLIE, 1_000u128),
                (ALICE_WLEZ_HOLDING, 0u128),
                (JEF_DEF, 0u128),
                (JEF_HOLDER, 1_000u128),
            ] {
                accounts.insert(
                    who,
                    AccountData::default().with_actor_state(
                        NATIVE_TOKEN_PROGRAM_ID,
                        native_token::encode_balance(balance),
                    ),
                );
            }
            Self {
                accounts,
                pdas: Pdas::derive(&WLEZ_PROGRAM),
            }
        }

        fn submit(
            &mut self,
            root: Actor,
            declared: &[Actor],
            signers: &[AccountId],
            message: &impl BorshSerialize,
        ) -> Result<Vec<(Actor, ProgramEvent)>, SimError> {
            let actors: Vec<(Actor, Authority)> = declared
                .iter()
                .copied()
                .map(|actor| {
                    let auth = if signers.contains(&actor.account_id) {
                        Authority::Signer
                    } else {
                        Authority::None
                    };
                    (actor, auth)
                })
                .collect();
            let ctx = PublicExecutionContext::new(actors, signers.iter().copied());
            let entry = TransactionEntry::Sync(RootCall {
                to: root,
                message: borsh::to_vec(message).expect("message encodes"),
            });
            let exec = WholeExecution::new(ctx, entry, Vec::new(), None, &[])?;
            let mut env = SimEnv {
                accounts: &self.accounts,
            };
            let outcome = exec.execute(&mut env)?;
            assert!(
                outcome.public.async_messages.is_empty(),
                "unexpected unpromoted async messages: {:?}",
                outcome.public.async_messages
            );
            for (account_id, data) in outcome.public.accounts {
                self.accounts.entry(account_id).or_default().update(&data);
            }
            Ok(outcome.public.events)
        }

        fn create_token(&mut self) {
            let actors = create_token_actors(WLEZ_PROGRAM, TOKEN_PROGRAM);
            self.submit(
                Actor::new(WLEZ_PROGRAM, WLEZ_PROGRAM),
                &actors,
                &[WLEZ_PROGRAM],
                &Instruction::CreateToken {
                    token_program: TOKEN_PROGRAM,
                    name: DEFAULT_TOKEN_NAME.to_owned(),
                },
            )
            .expect("CreateToken succeeds");
            self.assert_invariant();
        }

        fn wrap(
            &mut self,
            from: AccountId,
            to_holding: AccountId,
            amount: u128,
            signers: &[AccountId],
        ) -> Result<Vec<(Actor, ProgramEvent)>, SimError> {
            let actors = wrap_actors(WLEZ_PROGRAM, TOKEN_PROGRAM, from, to_holding);
            self.submit(
                Actor::new(self.pdas.settings, WLEZ_PROGRAM),
                &actors,
                signers,
                &Instruction::Wrap {
                    from,
                    to_holding,
                    amount,
                },
            )
        }

        fn unwrap(
            &mut self,
            from_holding: AccountId,
            to: AccountId,
            amount: u128,
            signers: &[AccountId],
        ) -> Result<Vec<(Actor, ProgramEvent)>, SimError> {
            let actors = unwrap_actors(WLEZ_PROGRAM, TOKEN_PROGRAM, from_holding, to);
            self.submit(
                Actor::new(self.pdas.settings, WLEZ_PROGRAM),
                &actors,
                signers,
                &Instruction::Unwrap {
                    from_holding,
                    to,
                    amount,
                },
            )
        }

        fn native_balance(&self, account: AccountId) -> u128 {
            self.accounts
                .get(&account)
                .map(|d| d.native_balance().expect("canonical native balance"))
                .unwrap_or(0)
        }

        fn wlez_supply(&self) -> u128 {
            let bytes = self
                .accounts
                .get(&self.pdas.definition)
                .expect("definition account exists")
                .actor_state(TOKEN_PROGRAM);
            match TokenState::decode(bytes) {
                Some(TokenState::Definition(def)) => def.total_supply,
                other => panic!("expected wLEZ definition, got {other:?}"),
            }
        }

        fn token_balance(&self, account: AccountId) -> u128 {
            let Some(data) = self.accounts.get(&account) else {
                return 0;
            };
            match TokenState::decode(data.actor_state(TOKEN_PROGRAM)) {
                Some(TokenState::Holding(h)) => h.balance,
                None => 0,
                other => panic!("expected holding, got {other:?}"),
            }
        }

        fn assert_invariant(&self) {
            check_backing_invariant(self.native_balance(self.pdas.vault), self.wlez_supply())
                .expect("vault native LEZ must equal wLEZ total_supply");
        }
    }

    #[test]
    fn create_token_is_write_once_and_header_only() {
        let mut chain = SimChain::new();
        let actors = create_token_actors(WLEZ_PROGRAM, TOKEN_PROGRAM);

        // Non-header account cannot run CreateToken.
        let err = chain
            .submit(
                Actor::new(ALICE, WLEZ_PROGRAM),
                &[Actor::new(ALICE, WLEZ_PROGRAM)],
                &[ALICE],
                &Instruction::CreateToken {
                    token_program: TOKEN_PROGRAM,
                    name: DEFAULT_TOKEN_NAME.to_owned(),
                },
            )
            .unwrap_err();
        assert!(
            matches!(err, SimError::Panic(ref m) if m.contains("program header account")),
            "got {err:?}"
        );

        // Legitimate CreateToken succeeds.
        chain.create_token();
        assert_eq!(chain.wlez_supply(), 0);
        assert_eq!(chain.native_balance(chain.pdas.vault), 0);

        // Second CreateToken is refused.
        let again = chain
            .submit(
                Actor::new(WLEZ_PROGRAM, WLEZ_PROGRAM),
                &actors,
                &[WLEZ_PROGRAM],
                &Instruction::CreateToken {
                    token_program: TOKEN_PROGRAM,
                    name: "evil".to_owned(),
                },
            )
            .unwrap_err();
        assert!(
            matches!(again, SimError::Panic(ref m) if m.contains("already initialized")),
            "got {again:?}"
        );
        chain.assert_invariant();
    }

    #[test]
    fn two_users_wrap_and_unwrap_in_turns_preserving_invariant_after_every_step() {
        let mut chain = SimChain::new();
        chain.create_token();

        // Alice wraps 3,000 into her own account (auto-initializes her wLEZ holding).
        chain.wrap(ALICE, ALICE, 3_000, &[ALICE]).unwrap();
        chain.assert_invariant();
        assert_eq!(chain.native_balance(ALICE), 7_000);
        assert_eq!(chain.token_balance(ALICE), 3_000);
        assert_eq!(chain.wlez_supply(), 3_000);

        // Bob wraps 5,500 into his own account.
        chain.wrap(BOB, BOB, 5_500, &[BOB]).unwrap();
        chain.assert_invariant();
        assert_eq!(chain.native_balance(BOB), 14_500);
        assert_eq!(chain.token_balance(BOB), 5_500);
        assert_eq!(chain.wlez_supply(), 8_500);

        // Alice wraps 1,000 more into her already-initialized holding.
        chain.wrap(ALICE, ALICE, 1_000, &[ALICE]).unwrap();
        chain.assert_invariant();
        assert_eq!(chain.native_balance(ALICE), 6_000);
        assert_eq!(chain.token_balance(ALICE), 4_000);
        assert_eq!(chain.wlez_supply(), 9_500);

        // Bob unwraps 2,000 to himself.
        chain.unwrap(BOB, BOB, 2_000, &[BOB]).unwrap();
        chain.assert_invariant();
        assert_eq!(chain.native_balance(BOB), 16_500);
        assert_eq!(chain.token_balance(BOB), 3_500);
        assert_eq!(chain.wlez_supply(), 7_500);

        // Alice unwraps 1,500 and sends native LEZ to Charlie.
        chain.unwrap(ALICE, CHARLIE, 1_500, &[ALICE]).unwrap();
        chain.assert_invariant();
        assert_eq!(chain.native_balance(CHARLIE), 2_500);
        assert_eq!(chain.token_balance(ALICE), 2_500);
        assert_eq!(chain.wlez_supply(), 6_000);

        // Alice wraps 500 into a separate holding account (e.g. when main account holds JEF).
        chain
            .wrap(ALICE, ALICE_WLEZ_HOLDING, 500, &[ALICE, ALICE_WLEZ_HOLDING])
            .unwrap();
        chain.assert_invariant();
        assert_eq!(chain.token_balance(ALICE_WLEZ_HOLDING), 500);
        assert_eq!(chain.wlez_supply(), 6_500);

        // Unwrap everything back to 0.
        chain
            .unwrap(ALICE_WLEZ_HOLDING, ALICE, 500, &[ALICE_WLEZ_HOLDING])
            .unwrap();
        chain.assert_invariant();
        chain.unwrap(ALICE, ALICE, 2_500, &[ALICE]).unwrap();
        chain.assert_invariant();
        chain.unwrap(BOB, BOB, 3_500, &[BOB]).unwrap();
        chain.assert_invariant();
        assert_eq!(chain.wlez_supply(), 0);
        assert_eq!(chain.native_balance(chain.pdas.vault), 0);

        // Can wrap again after vault returns to 0 (vault stays admitted!).
        chain.wrap(ALICE, ALICE, 100, &[ALICE]).unwrap();
        chain.assert_invariant();
        assert_eq!(chain.wlez_supply(), 100);
    }

    #[test]
    fn refuses_over_unwrap_and_keeps_state_unchanged() {
        let mut chain = SimChain::new();
        chain.create_token();
        chain.wrap(ALICE, ALICE, 1_000, &[ALICE]).unwrap();
        chain.assert_invariant();

        let err = chain.unwrap(ALICE, ALICE, 1_001, &[ALICE]).unwrap_err();
        assert!(
            matches!(err, SimError::Panic(ref m) if m.contains("insufficient balance")),
            "got {err:?}"
        );
        chain.assert_invariant();
        assert_eq!(chain.token_balance(ALICE), 1_000);
        assert_eq!(chain.native_balance(ALICE), 9_000);
    }

    #[test]
    fn refuses_unwrap_of_another_persons_wlez() {
        let mut chain = SimChain::new();
        chain.create_token();
        chain.wrap(ALICE, ALICE, 1_000, &[ALICE]).unwrap();
        chain.assert_invariant();

        // Bob tries to unwrap Alice's holding to Bob, signing only as Bob.
        let err = chain.unwrap(ALICE, BOB, 500, &[BOB]).unwrap_err();
        assert!(
            matches!(err, SimError::Panic(ref m) if m.contains("holding owner must authorize")),
            "got {err:?}"
        );
        chain.assert_invariant();
        assert_eq!(chain.token_balance(ALICE), 1_000);
        assert_eq!(chain.native_balance(BOB), 20_000);
    }

    #[test]
    fn refuses_wrap_zero_and_unwrap_zero() {
        let mut chain = SimChain::new();
        chain.create_token();
        chain.wrap(ALICE, ALICE, 500, &[ALICE]).unwrap();

        let err = chain.wrap(ALICE, ALICE, 0, &[ALICE]).unwrap_err();
        assert!(
            matches!(err, SimError::Panic(ref m) if m.contains("wrap amount must be nonzero")),
            "got {err:?}"
        );

        let err = chain.unwrap(ALICE, ALICE, 0, &[ALICE]).unwrap_err();
        assert!(
            matches!(err, SimError::Panic(ref m) if m.contains("unwrap amount must be nonzero")),
            "got {err:?}"
        );
        chain.assert_invariant();
    }

    #[test]
    fn refuses_wrap_with_insufficient_native_lez() {
        let mut chain = SimChain::new();
        chain.create_token();

        // Charlie holds 1,000 LEZ and attempts to wrap 1,001.
        let err = chain.wrap(CHARLIE, CHARLIE, 1_001, &[CHARLIE]).unwrap_err();
        assert!(
            matches!(
                err,
                SimError::Native(native_token::TransferError::InsufficientBalance { account_id })
                    if account_id == CHARLIE
            ),
            "got {err:?}"
        );
        chain.assert_invariant();
        assert_eq!(chain.native_balance(CHARLIE), 1_000);
        assert_eq!(chain.token_balance(CHARLIE), 0);
        assert_eq!(chain.wlez_supply(), 0);
    }

    #[test]
    fn refuses_unwrap_using_a_different_token_holding() {
        let mut chain = SimChain::new();
        chain.create_token();
        // Alice locks 1,000 LEZ so the vault has funds to steal if the check were missing.
        chain.wrap(ALICE, ALICE, 1_000, &[ALICE]).unwrap();
        chain.assert_invariant();

        // Create a separate JEF token on the SAME token program with 10,000 supply to JEF_HOLDER.
        chain
            .submit(
                Actor::new(JEF_DEF, TOKEN_PROGRAM),
                &[
                    Actor::new(JEF_DEF, TOKEN_PROGRAM),
                    Actor::new(JEF_HOLDER, TOKEN_PROGRAM),
                ],
                &[JEF_DEF, JEF_HOLDER],
                &TokenMessage::NewDefinition {
                    name: "JEF".to_owned(),
                    total_supply: 10_000,
                    mint_authority: None,
                    holding: JEF_HOLDER,
                },
            )
            .expect("create JEF token");

        // JEF_HOLDER attempts to unwrap 500 JEF as if it were wLEZ.
        let err = chain
            .unwrap(JEF_HOLDER, JEF_HOLDER, 500, &[JEF_HOLDER])
            .unwrap_err();
        assert!(
            matches!(err, SimError::Panic(ref m) if m.contains("recipient holds another token")),
            "got {err:?}"
        );
        chain.assert_invariant();
        assert_eq!(chain.token_balance(JEF_HOLDER), 10_000);
        assert_eq!(chain.native_balance(JEF_HOLDER), 1_000);
        assert_eq!(chain.native_balance(chain.pdas.vault), 1_000);
    }

    #[test]
    fn refuses_unwrap_to_vault_and_wrap_with_missing_vault_declaration() {
        let mut chain = SimChain::new();
        chain.create_token();
        chain.wrap(ALICE, ALICE, 1_000, &[ALICE]).unwrap();

        // Unwrap to vault_pda is refused.
        let err = chain
            .unwrap(ALICE, chain.pdas.vault, 100, &[ALICE])
            .unwrap_err();
        assert!(
            matches!(err, SimError::Panic(ref m) if m.contains("into the vault")),
            "got {err:?}"
        );

        // Wrap omitting (vault_pda, NATIVE) from declared actors is refused by Executor.
        let incomplete_actors = vec![
            Actor::new(chain.pdas.settings, WLEZ_PROGRAM),
            Actor::native_balance(ALICE),
            Actor::new(chain.pdas.definition, TOKEN_PROGRAM),
            Actor::new(ALICE, TOKEN_PROGRAM),
        ];
        let err = chain
            .submit(
                Actor::new(chain.pdas.settings, WLEZ_PROGRAM),
                &incomplete_actors,
                &[ALICE],
                &Instruction::Wrap {
                    from: ALICE,
                    to_holding: ALICE,
                    amount: 100,
                },
            )
            .unwrap_err();
        assert!(
            matches!(err, SimError::Exec(ExecutionError::UndeclaredActor { .. })),
            "got {err:?}"
        );
        chain.assert_invariant();
    }

    #[test]
    fn unsolicited_donations_do_not_dos_wrap_or_unwrap() {
        let mut chain = SimChain::new();
        chain.create_token();
        chain.wrap(ALICE, ALICE, 1_000, &[ALICE]).unwrap();

        // Unsolicited native LEZ donation directly to vault_pda.
        chain
            .submit(
                Actor::native_balance(BOB),
                &[
                    Actor::native_balance(BOB),
                    Actor::native_balance(chain.pdas.vault),
                ],
                &[BOB],
                &native_token::Message::Transfer {
                    to: chain.pdas.vault,
                    amount: 7,
                },
            )
            .expect("native donation");

        // Unsolicited wLEZ donation directly to burn_holding_pda.
        chain
            .submit(
                Actor::new(ALICE, TOKEN_PROGRAM),
                &[
                    Actor::new(ALICE, TOKEN_PROGRAM),
                    Actor::new(chain.pdas.burn_holding, TOKEN_PROGRAM),
                ],
                &[ALICE],
                &TokenMessage::Transfer {
                    to: chain.pdas.burn_holding,
                    amount: 50,
                },
            )
            .expect("wLEZ donation to burn_holding");

        // Normal wrap and unwrap still work; vault remains >= total_supply.
        chain.wrap(BOB, BOB, 500, &[BOB]).unwrap();
        chain.unwrap(ALICE, ALICE, 950, &[ALICE]).unwrap();
        chain.unwrap(BOB, BOB, 500, &[BOB]).unwrap();
        assert_eq!(chain.wlez_supply(), 50); // the 50 wLEZ stranded in burn_holding
        assert_eq!(chain.native_balance(chain.pdas.vault), 57); // 50 backing + 7 donated LEZ
    }
}
