use lee_core::{
    account::{AccountId, Actor},
    program::{ReceiveInput, Response},
};
use token_core::{
    event::{Minted, TokenEvent as _},
    Internal, TokenDefinition, TokenState,
};

use crate::{assert_authority, definition_state, forward_as_authority, token_actor};

pub(crate) fn mint(
    input: &ReceiveInput,
    definition: AccountId,
    to: AccountId,
    amount: u128,
) -> Response {
    if definition == input.receiver.account_id {
        assert!(
            input.is_authorized(),
            "definition must authorize minting as its own authority"
        );
        let state = definition_state(input);
        assert_authority(&state, definition);
        raise_supply(input, state, to, amount)
    } else {
        forward_as_authority(input, definition, &Internal::IncreaseSupply { to, amount })
    }
}

pub(crate) fn increase_supply(
    input: &ReceiveInput,
    from: Actor,
    to: AccountId,
    amount: u128,
) -> Response {
    let definition = definition_state(input);
    assert_authority(&definition, from.account_id);
    raise_supply(input, definition, to, amount)
}

fn raise_supply(
    input: &ReceiveInput,
    mut definition: TokenDefinition,
    to: AccountId,
    amount: u128,
) -> Response {
    definition.total_supply = definition
        .total_supply
        .checked_add(amount)
        .expect("total supply overflow");
    let definition_id = input.receiver.account_id;
    Response::set_state(TokenState::Definition(definition).encode())
        .send_async(
            token_actor(input, to),
            &Internal::IncreaseBalance {
                definition: definition_id,
                amount,
            },
        )
        .event(
            Minted {
                definition: definition_id,
                to,
                amount,
            }
            .to_program_event(),
        )
}
