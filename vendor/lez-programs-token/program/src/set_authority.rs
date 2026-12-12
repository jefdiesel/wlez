use lee_core::{
    account::{AccountId, Actor},
    program::{ReceiveInput, Response},
};
use token_core::{
    event::{AuthorityChanged, TokenEvent as _},
    Internal, TokenDefinition, TokenState,
};

use crate::{assert_authority, assert_not_zero, definition_state, forward_as_authority};

pub(crate) fn set_authority(
    input: &ReceiveInput,
    definition: AccountId,
    new_authority: Option<AccountId>,
) -> Response {
    assert_not_zero(new_authority);
    if definition == input.receiver.account_id {
        assert!(
            input.is_authorized(),
            "definition must authorize changing its own authority"
        );
        let state = definition_state(input);
        assert_authority(&state, definition);
        replace_authority(input, state, new_authority)
    } else {
        forward_as_authority(
            input,
            definition,
            &Internal::ChangeAuthority { new_authority },
        )
    }
}

pub(crate) fn change_authority(
    input: &ReceiveInput,
    from: Actor,
    new_authority: Option<AccountId>,
) -> Response {
    assert_not_zero(new_authority);
    let definition = definition_state(input);
    assert_authority(&definition, from.account_id);
    replace_authority(input, definition, new_authority)
}

fn replace_authority(
    input: &ReceiveInput,
    mut definition: TokenDefinition,
    new_authority: Option<AccountId>,
) -> Response {
    let old = definition.authority;
    definition.authority = new_authority;
    Response::set_state(TokenState::Definition(definition).encode()).event(
        AuthorityChanged {
            definition: input.receiver.account_id,
            old,
            new: new_authority,
        }
        .to_program_event(),
    )
}
