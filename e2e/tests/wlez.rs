//! Full-guest integration tests for wLEZ running real compiled RISC-V guest ELFs
//! (`WLEZ_GUEST_ELF` and `TOKEN_GUEST_ELF`) through LEZ v0.4.1's `V03State` execution engine.
//!
//! Run with: `RISC0_DEV_MODE=1 cargo test -p wlez-e2e --features guests`

use std::borrow::Cow;

use borsh::BorshSerialize;
use lee::{
    error::LeeError,
    program::Program,
    public_transaction::Message,
    test_utils::{signed_by, witness_for, TestSigner},
    PublicTransaction, V03State,
};
use lee_core::{
    account::{Account, AccountId, Actor},
    native_token,
    program::TransactionEvent,
};
use token_core::{Message as TokenMessage, TokenState};
use wlez_core::{
    check_backing_invariant, create_token_actors, unwrap_actors, wrap_actors, Instruction, Pdas,
    DEFAULT_TOKEN_NAME,
};
use wlez_methods::{TOKEN_GUEST_ELF, WLEZ_GUEST_ELF};

fn deploy_at(programs: &[(AccountId, &'static [u8])]) -> V03State {
    V03State::new().with_programs_at(programs.iter().map(|(id, elf)| {
        (
            *id,
            Program::new(Cow::Borrowed(*elf)).expect("guest ELF loads"),
            true,
        )
    }))
}

fn submit(
    state: &mut V03State,
    root: Actor,
    declared: &[Actor],
    signers: &[&TestSigner],
    message: &impl BorshSerialize,
) -> Result<Vec<TransactionEvent>, LeeError> {
    let nonces = signers
        .iter()
        .map(|signer| {
            let id = signer.account_id();
            (id, state.get_account_by_id(id).nonce)
        })
        .collect();
    let declared = signed_by(
        declared.iter().copied(),
        signers.iter().map(|s| s.account_id()),
    );
    let tx = Message::try_new(root, declared, nonces, message).expect("tx message encodes");
    let witness_set = witness_for(&tx, signers);
    state.transition_from_public_transaction(&PublicTransaction::new(tx, witness_set), 1, 0)
}

fn assert_refused<T: std::fmt::Debug>(result: &Result<T, LeeError>, reason: &str) {
    assert!(
        matches!(result, Err(LeeError::ProgramExecutionFailed(message)) if message.contains(reason)),
        "expected refusal containing {reason:?}, got {result:?}"
    );
}

struct Chain {
    state: V03State,
    wlez_header: TestSigner,
    wlez_program: AccountId,
    token_program: AccountId,
    pdas: Pdas,
}

impl Chain {
    fn new(funded_users: &[(&TestSigner, u128)]) -> Self {
        let wlez_header = TestSigner::new(10);
        let wlez_program = wlez_header.account_id();
        let token_program = AccountId::new([0xA0; 32]);
        let pdas = Pdas::derive(&wlez_program);

        let mut public_accounts: Vec<(AccountId, Account)> = funded_users
            .iter()
            .map(|(signer, balance)| (signer.account_id(), Account::funded(*balance)))
            .collect();
        // The program header account already exists (deployed above): adding it here as a plain
        // account would replace the program, and CreateToken would fail with UnknownProgram.

        let state = deploy_at(&[
            (wlez_program, WLEZ_GUEST_ELF),
            (token_program, TOKEN_GUEST_ELF),
        ])
        .with_public_accounts(public_accounts);

        Self {
            state,
            wlez_header,
            wlez_program,
            token_program,
            pdas,
        }
    }

    fn create_token(&mut self) {
        let declared = create_token_actors(self.wlez_program, self.token_program);
        submit(
            &mut self.state,
            Actor::new(self.wlez_program, self.wlez_program),
            &declared,
            &[&self.wlez_header],
            &Instruction::CreateToken {
                token_program: self.token_program,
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
        signers: &[&TestSigner],
    ) -> Result<Vec<TransactionEvent>, LeeError> {
        let declared = wrap_actors(self.wlez_program, self.token_program, from, to_holding);
        submit(
            &mut self.state,
            Actor::new(self.pdas.settings, self.wlez_program),
            &declared,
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
        signers: &[&TestSigner],
    ) -> Result<Vec<TransactionEvent>, LeeError> {
        let declared = unwrap_actors(self.wlez_program, self.token_program, from_holding, to);
        submit(
            &mut self.state,
            Actor::new(self.pdas.settings, self.wlez_program),
            &declared,
            signers,
            &Instruction::Unwrap {
                from_holding,
                to,
                amount,
            },
        )
    }

    fn native_balance(&self, id: AccountId) -> u128 {
        self.state
            .get_account_by_id(id)
            .data
            .native_balance()
            .expect("canonical native balance")
    }

    fn wlez_supply(&self) -> u128 {
        let account = self.state.get_account_by_id(self.pdas.definition);
        let state = account.data.actor_state(self.token_program);
        match TokenState::decode(state) {
            Some(TokenState::Definition(def)) => def.total_supply,
            other => panic!("expected wLEZ definition, got {other:?}"),
        }
    }

    fn token_balance(&self, id: AccountId) -> u128 {
        let account = self.state.get_account_by_id(id);
        let state = account.data.actor_state(self.token_program);
        match TokenState::decode(state) {
            Some(TokenState::Holding(h)) => h.balance,
            None => 0,
            other => panic!("expected token holding, got {other:?}"),
        }
    }

    fn assert_invariant(&self) {
        check_backing_invariant(self.native_balance(self.pdas.vault), self.wlez_supply())
            .expect("vault native LEZ must equal wLEZ total_supply");
    }
}

#[test]
fn two_users_wrap_and_unwrap_in_turns_with_invariant_after_every_step() {
    let alice = TestSigner::new(1);
    let bob = TestSigner::new(2);
    let charlie = TestSigner::new(3);
    let (a, b, c) = (alice.account_id(), bob.account_id(), charlie.account_id());

    let mut chain = Chain::new(&[(&alice, 10_000), (&bob, 20_000), (&charlie, 1_000)]);
    chain.create_token();

    chain.wrap(a, a, 4_000, &[&alice]).expect("alice wraps");
    chain.assert_invariant();
    assert_eq!(chain.native_balance(a), 6_000);
    assert_eq!(chain.token_balance(a), 4_000);

    chain.wrap(b, b, 7_500, &[&bob]).expect("bob wraps");
    chain.assert_invariant();
    assert_eq!(chain.native_balance(b), 12_500);
    assert_eq!(chain.token_balance(b), 7_500);

    chain.unwrap(a, a, 1_500, &[&alice]).expect("alice unwraps");
    chain.assert_invariant();
    assert_eq!(chain.native_balance(a), 7_500);
    assert_eq!(chain.token_balance(a), 2_500);

    // Bob unwraps 3,000 directly to Charlie.
    chain
        .unwrap(b, c, 3_000, &[&bob])
        .expect("bob unwraps to charlie");
    chain.assert_invariant();
    assert_eq!(chain.native_balance(c), 4_000);
    assert_eq!(chain.token_balance(b), 4_500);

    // Both unwrap completely back to zero supply.
    chain.unwrap(a, a, 2_500, &[&alice]).expect("alice empties");
    chain.assert_invariant();
    chain.unwrap(b, b, 4_500, &[&bob]).expect("bob empties");
    chain.assert_invariant();
    assert_eq!(chain.wlez_supply(), 0);
    assert_eq!(chain.native_balance(chain.pdas.vault), 0);
}

#[test]
fn refuses_over_unwrap_other_users_wlez_wrap_zero_and_foreign_token() {
    let alice = TestSigner::new(1);
    let bob = TestSigner::new(2);
    let jef_def = TestSigner::new(3);
    let jef_holder = TestSigner::new(4);
    let (a, b) = (alice.account_id(), bob.account_id());

    let mut chain = Chain::new(&[
        (&alice, 10_000),
        (&bob, 10_000),
        (&jef_def, 0),
        (&jef_holder, 1_000),
    ]);
    chain.create_token();
    chain.wrap(a, a, 2_000, &[&alice]).expect("alice wraps");
    chain.assert_invariant();

    // 1. Over-unwrap is refused.
    let over = chain.unwrap(a, a, 2_001, &[&alice]);
    assert_refused(&over, "insufficient balance");
    chain.assert_invariant();
    assert_eq!(chain.token_balance(a), 2_000);

    // 2. Unwrap of another person's wLEZ is refused.
    let theft = chain.unwrap(a, b, 500, &[&bob]);
    assert_refused(&theft, "holding owner must authorize");
    chain.assert_invariant();
    assert_eq!(chain.token_balance(a), 2_000);
    assert_eq!(chain.native_balance(b), 10_000);

    // 3. Wrap 0 and Unwrap 0 are refused.
    let zero_wrap = chain.wrap(a, a, 0, &[&alice]);
    assert_refused(&zero_wrap, "wrap amount must be nonzero");
    let zero_unwrap = chain.unwrap(a, a, 0, &[&alice]);
    assert_refused(&zero_unwrap, "unwrap amount must be nonzero");
    chain.assert_invariant();

    // 4. Unwrap using a different token (JEF) on the same token program is refused.
    let (jdef, jhold) = (jef_def.account_id(), jef_holder.account_id());
    submit(
        &mut chain.state,
        Actor::new(jdef, chain.token_program),
        &[
            Actor::new(jdef, chain.token_program),
            Actor::new(jhold, chain.token_program),
        ],
        &[&jef_def, &jef_holder],
        &TokenMessage::NewDefinition {
            name: "JEF".to_owned(),
            total_supply: 5_000,
            mint_authority: None,
            holding: jhold,
        },
    )
    .expect("create JEF token");

    let wrong_token = chain.unwrap(jhold, jhold, 1_000, &[&jef_holder]);
    assert_refused(&wrong_token, "recipient holds another token");
    chain.assert_invariant();
    assert_eq!(chain.token_balance(jhold), 5_000);
    assert_eq!(chain.native_balance(chain.pdas.vault), 2_000);

    // 5. Unwrap to vault_pda is refused.
    let to_vault = chain.unwrap(a, chain.pdas.vault, 100, &[&alice]);
    assert_refused(&to_vault, "into the vault");
    chain.assert_invariant();

    // 6. Native donation directly to vault does not DoS subsequent unwrap.
    submit(
        &mut chain.state,
        Actor::native_balance(b),
        &[
            Actor::native_balance(b),
            Actor::native_balance(chain.pdas.vault),
        ],
        &[&bob],
        &native_token::Message::Transfer {
            to: chain.pdas.vault,
            amount: 5,
        },
    )
    .expect("native donation");
    chain
        .unwrap(a, a, 2_000, &[&alice])
        .expect("alice still unwraps after donation");
    assert_eq!(chain.wlez_supply(), 0);
    assert_eq!(chain.native_balance(chain.pdas.vault), 5);
}
