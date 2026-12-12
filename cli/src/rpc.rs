//! Minimal LEZ v0.4.1 JSON-RPC client for read-only chain queries (`getAccountView`,
//! `getLastBlockId`, `getChannelId`, `getZoneId`).

use lee_core::{
    account::AccountId,
    native_token::{self, NATIVE_TOKEN_PROGRAM_ID},
};
use serde_json::{json, Value};
use token_core::{TokenDefinition, TokenHolding, TokenState};
use wlez_core::{Pdas, Settings, WlezState};

pub fn rpc_call(rpc_url: &str, method: &str, params: Value) -> Result<Value, String> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    let resp: Value = ureq::post(rpc_url)
        .set("Content-Type", "application/json")
        .send_json(body)
        .map_err(|e| format!("rpc {method}: {e}"))?
        .into_json()
        .map_err(|e| format!("rpc {method} decode: {e}"))?;
    if let Some(err) = resp.get("error").filter(|v| !v.is_null()) {
        return Err(format!("rpc {method}: {err}"));
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

/// Query `getZoneId` on a LEZ v0.4.1 sequencer, returning the 32-byte zone identifier.
pub fn fetch_zone_id(rpc_url: &str) -> Result<[u8; 32], String> {
    let result = rpc_call(rpc_url, "getZoneId", json!([]))?;
    let bytes: Vec<u8> = match result {
        Value::String(id) => hex::decode(id.trim().trim_start_matches("0x").trim_start_matches("0X"))
            .map_err(|e| format!("getZoneId: invalid hex '{id}': {e}"))?,
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_u64()
                    .and_then(|b| u8::try_from(b).ok())
                    .ok_or_else(|| "getZoneId: bad byte in array".to_owned())
            })
            .collect::<Result<Vec<u8>, String>>()?,
        other => return Err(format!("getZoneId: unexpected answer {other}")),
    };
    bytes
        .try_into()
        .map_err(|_| "getZoneId: expected 32-byte zone id".to_owned())
}

/// Fetches raw actor state bytes for `(account, program)` via `getAccountView`.
pub fn fetch_actor_state(
    rpc_url: &str,
    account: AccountId,
    program: AccountId,
) -> Result<Vec<u8>, String> {
    let params = json!([{
        "account_id": account.to_string(),
        "program_account_id": program.to_string(),
    }]);
    let res = rpc_call(rpc_url, "getAccountView", params)?;
    decode_actor_state_response(&res, program)
}

pub fn decode_actor_state_response(res: &Value, program: AccountId) -> Result<Vec<u8>, String> {
    if res.is_null() {
        return Ok(Vec::new());
    }
    let Some(data) = res.get("data").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    let states = data
        .get("actor_states")
        .or_else(|| data.get("shards"))
        .and_then(Value::as_object);
    let Some(states) = states else {
        return Ok(Vec::new());
    };
    let key = program.to_string();
    let Some(val) = states.get(&key) else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    if let Some(arr) = val.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let b = item
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| "invalid byte in actor_states array".to_owned())?;
            out.push(b);
        }
        return Ok(out);
    }
    if let Some(s) = val.as_str() {
        return decode_base64(s);
    }
    Err(format!("unexpected actor_states value type: {val}"))
}

pub fn fetch_native_balance(rpc_url: &str, account: AccountId) -> Result<u128, String> {
    let bytes = fetch_actor_state(rpc_url, account, NATIVE_TOKEN_PROGRAM_ID)?;
    native_token::decode_balance(&bytes)
        .map_err(|e| format!("decode native balance for {account}: {e}"))
}

pub fn fetch_settings(rpc_url: &str, program: AccountId) -> Result<Option<Settings>, String> {
    let pdas = Pdas::derive(&program);
    let bytes = fetch_actor_state(rpc_url, pdas.settings, program)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    match borsh::from_slice::<WlezState>(&bytes)
        .map_err(|e| format!("decode settings at {}: {e}", pdas.settings))?
    {
        WlezState::Settings(settings) => Ok(Some(settings)),
        WlezState::Vault => Err(format!("unexpected vault state at {}", pdas.settings)),
    }
}

pub fn fetch_token_definition(
    rpc_url: &str,
    token_program: AccountId,
    definition: AccountId,
) -> Result<Option<TokenDefinition>, String> {
    let bytes = fetch_actor_state(rpc_url, definition, token_program)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    match borsh::from_slice::<TokenState>(&bytes)
        .map_err(|e| format!("decode token definition at {definition}: {e}"))?
    {
        TokenState::Definition(def) => Ok(Some(def)),
        TokenState::Holding(_) => Err(format!("expected token definition at {definition}, found holding")),
    }
}

pub fn fetch_token_holding(
    rpc_url: &str,
    token_program: AccountId,
    holding: AccountId,
) -> Result<Option<TokenHolding>, String> {
    let bytes = fetch_actor_state(rpc_url, holding, token_program)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    match borsh::from_slice::<TokenState>(&bytes)
        .map_err(|e| format!("decode token holding at {holding}: {e}"))?
    {
        TokenState::Holding(h) => Ok(Some(h)),
        TokenState::Definition(_) => Err(format!("expected token holding at {holding}, found definition")),
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() % 4 != 0 {
        return Err("invalid base64 length".to_owned());
    }
    let val = |c: u8| -> Result<u8, String> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("invalid base64 character: {}", c as char)),
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wlez_core::STATE_VERSION;

    #[test]
    fn decodes_actor_state_from_byte_array_and_base64() {
        let program = AccountId::new([0x11; 32]);
        let state = WlezState::Settings(Settings {
            version: STATE_VERSION,
            token_program: AccountId::new([0x22; 32]),
            definition: wlez_core::definition_address(&program),
            name: "wLEZ".to_owned(),
        });
        let raw = state.encode();

        let arr_resp = json!({
            "nonce": 0,
            "data": {
                "actor_states": {
                    program.to_string(): raw,
                }
            }
        });
        let got = decode_actor_state_response(&arr_resp, program).unwrap();
        assert_eq!(got, raw);

        // Known base64 test vector ("wLEZ" -> "d0xFWg==")
        let b64_resp = json!({
            "data": {
                "actor_states": {
                    program.to_string(): "d0xFWg==",
                }
            }
        });
        let got_b64 = decode_actor_state_response(&b64_resp, program).unwrap();
        assert_eq!(got_b64, b"wLEZ");
    }
}
