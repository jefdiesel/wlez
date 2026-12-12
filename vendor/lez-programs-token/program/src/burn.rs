use lee_core::{
    account::Actor,
    program::{ReceiveInput, Response},
};
use token_core::{
    event::{Burned, TokenEvent as _},
    Internal, TokenState,
};

use crate::{definition_state, holding_state, token_actor};

pub(crate) fn burn(input: &ReceiveInput, amount: u128) -> Response {
    assert!(input.is_authorized(), "holding must authorize the burn");
    let mut holding = holding_state(input);
    holding.balance = holding
        .balance
        .checked_sub(amount)
        .expect("insufficient balance");
    let definition = holding.definition_id;
    Response::set_state(TokenState::Holding(holding).encode()).send_sync(
        token_actor(input, definition),
        &Internal::DecreaseSupply { amount },
    )
}

pub(crate) fn decrease_supply(input: &ReceiveInput, from: Actor, amount: u128) -> Response {
    let mut definition = definition_state(input);
    definition.total_supply = definition
        .total_supply
        .checked_sub(amount)
        .expect("burn exceeds total supply");
    let event = Burned {
        definition: input.receiver.account_id,
        holding: from.account_id,
        amount,
    };
    Response::set_state(TokenState::Definition(definition).encode()).event(event.to_program_event())
}
