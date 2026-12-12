use lee_core::{
    account::{AccountId, Actor},
    program::{ReceiveInput, Response, SyncMessage},
};
use token_core::{Internal, TokenHolding, TokenState};

use crate::{definition_state, token_actor};

pub(crate) fn initialize_holding(input: &ReceiveInput, definition: AccountId) -> Response {
    assert!(
        input.is_authorized(),
        "holding account must authorize its initialization"
    );
    match TokenState::decode(&input.pre_state) {
        None => Response::keep_state().send(
            SyncMessage::new(token_actor(input, definition), &Internal::RequestHolding)
                .with_grants([input.receiver]),
        ),
        Some(TokenState::Holding(holding)) if holding.definition_id == definition => {
            Response::keep_state()
        }
        Some(TokenState::Holding(_) | TokenState::Definition(_)) => {
            panic!("account already holds another token state")
        }
    }
}

pub(crate) fn request_holding(input: &ReceiveInput, from: Actor) -> Response {
    let _ = definition_state(input);
    Response::keep_state().send(
        SyncMessage::new(
            from,
            &Internal::InitHolding {
                definition: input.receiver.account_id,
                amount: 0,
            },
        )
        .with_lent_grant(input),
    )
}

pub(crate) fn init_holding(
    input: &ReceiveInput,
    from: Actor,
    definition: AccountId,
    amount: u128,
) -> Response {
    assert!(input.pre_state.is_empty(), "holding account must be empty");
    assert!(
        input.is_authorized(),
        "holding account must authorize its initialization"
    );
    assert!(
        from.account_id == definition,
        "only the definition initializes its holdings"
    );
    Response::set_state(
        TokenState::Holding(TokenHolding {
            definition_id: definition,
            balance: amount,
        })
        .encode(),
    )
}
