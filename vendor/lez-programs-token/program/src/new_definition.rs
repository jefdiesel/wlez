use lee_core::{
    account::AccountId,
    program::{ReceiveInput, Response, SyncMessage},
};
use token_core::{
    event::{NewDefinition, TokenEvent as _},
    Internal, TokenDefinition, TokenState, MAX_NAME_LEN,
};

use crate::{assert_not_zero, token_actor};

pub(crate) fn new_definition(
    input: &ReceiveInput,
    name: String,
    total_supply: u128,
    mint_authority: Option<AccountId>,
    holding: AccountId,
) -> Response {
    assert!(
        input.pre_state.is_empty(),
        "definition account must be empty"
    );
    assert!(
        input.is_authorized(),
        "definition account must authorize its creation"
    );
    assert!(
        !name.is_empty() && name.len() <= MAX_NAME_LEN,
        "token name must be 1 to {MAX_NAME_LEN} bytes"
    );
    assert_not_zero(mint_authority);
    let definition = input.receiver.account_id;
    assert!(
        holding != definition,
        "the initial holding must be another account than the definition"
    );

    let event = NewDefinition {
        definition,
        holding,
        name: name.clone(),
        total_supply,
        authority: mint_authority,
    };
    let state = TokenState::Definition(TokenDefinition {
        name,
        total_supply,
        authority: mint_authority,
    });
    Response::set_state(state.encode())
        .send(
            SyncMessage::new(
                token_actor(input, holding),
                &Internal::InitHolding {
                    definition,
                    amount: total_supply,
                },
            )
            .with_lent_grant(input),
        )
        .event(event.to_program_event())
}
