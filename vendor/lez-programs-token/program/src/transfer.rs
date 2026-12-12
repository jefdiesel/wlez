use lee_core::{
    account::{AccountId, Actor},
    program::{ReceiveInput, Response},
};
use token_core::{
    event::{TokenEvent as _, Transferred},
    Internal, TokenState,
};

use crate::{holding_state, token_actor};

pub(crate) fn transfer(input: &ReceiveInput, to: AccountId, amount: u128) -> Response {
    assert!(
        input.is_authorized(),
        "sender holding must authorize the transfer"
    );
    let mut holding = holding_state(input);
    holding.balance = holding
        .balance
        .checked_sub(amount)
        .expect("insufficient balance");
    let definition = holding.definition_id;
    Response::set_state(TokenState::Holding(holding).encode()).send_async(
        token_actor(input, to),
        &Internal::IncreaseBalance { definition, amount },
    )
}

pub(crate) fn increase_balance(
    input: &ReceiveInput,
    from: Actor,
    definition: AccountId,
    amount: u128,
) -> Response {
    let mut holding = match TokenState::decode(&input.pre_state) {
        Some(TokenState::Holding(holding)) => holding,
        None => panic!("recipient has no token holding; initialize it first"),
        Some(TokenState::Definition(_)) => panic!("recipient is a token definition"),
    };
    assert!(
        holding.definition_id == definition,
        "recipient holds another token"
    );
    holding.balance = holding
        .balance
        .checked_add(amount)
        .expect("balance overflow");

    let response = Response::set_state(TokenState::Holding(holding).encode());
    if from.account_id == definition {
        return response;
    }
    response.event(
        Transferred {
            definition,
            from: from.account_id,
            to: input.receiver.account_id,
            amount,
        }
        .to_program_event(),
    )
}
