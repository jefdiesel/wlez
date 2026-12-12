use lee_core::program::{ReceiveInput, Response, StateReply};

pub(crate) fn read_state(input: &ReceiveInput) -> Response {
    let reader = input.from.expect("ReadState needs a sender to reply to");
    Response::keep_state().send_sync(reader, &StateReply::from(input))
}
