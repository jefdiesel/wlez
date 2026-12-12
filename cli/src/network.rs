//! Network profiles for LEZ v0.4.1 (`--network testnet|local|<path>`).
//!
//! Program IDs, sequencer URLs, and zone IDs live in editable JSON profile files
//! (`networks/lez-testnet.json`, `networks/local.json`, or a user-supplied file) and are
//! never hard-coded in the CLI.

use std::path::PathBuf;

use lee_core::account::AccountId;
use serde_json::Value;

/// LEZ protocol version this CLI targets.
pub const LEZ_VERSION: &str = "0.4.1";

/// Built-in fallback copy of `networks/lez-testnet.json`.
pub const TESTNET_PROFILE_JSON: &str = include_str!("../../networks/lez-testnet.json");

/// Built-in fallback copy of `networks/local.json`.
pub const LOCAL_PROFILE_JSON: &str = include_str!("../../networks/local.json");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkProfile {
    pub name: String,
    pub lez_version: String,
    pub rpc: String,
    pub channel_id: String,
    pub zone_id: String,
    pub wlez_program: Option<AccountId>,
    pub token_program: Option<AccountId>,
    pub source: String,
}

impl NetworkProfile {
    /// Parse `zone_id` into 32 bytes when pinned, or `None` when empty.
    pub fn zone_id_bytes(&self) -> Result<Option<[u8; 32]>, String> {
        if self.zone_id.is_empty() {
            return Ok(None);
        }
        parse_hex32(&self.zone_id, "zone_id").map(Some)
    }
}

/// Parse an account ID from base58, `Public/<base58>`, or 64-character hex.
pub fn parse_account_id(raw: &str) -> Result<AccountId, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("account id cannot be empty".to_owned());
    }
    if trimmed.starts_with("Private/") || trimmed.starts_with("private/") {
        return Err(format!(
            "private account '{raw}' is not supported by wLEZ; use a public account"
        ));
    }
    let body = trimmed
        .strip_prefix("Public/")
        .or_else(|| trimmed.strip_prefix("public/"))
        .unwrap_or(trimmed);
    if body.len() == 64 && body.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes =
            hex::decode(body).map_err(|e| format!("invalid hex account id '{raw}': {e}"))?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| format!("account id '{raw}' must be 32 bytes"))?;
        return Ok(AccountId::new(arr));
    }
    body.parse::<AccountId>()
        .map_err(|e| format!("invalid account id '{raw}': {e}"))
}

/// Parse a 64-character hex identifier (optional `0x` prefix) into 32 bytes.
pub fn parse_hex32(text: &str, field: &str) -> Result<[u8; 32], String> {
    let bare = text
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    let bytes = hex::decode(bare).map_err(|e| format!("{field}: invalid hex '{text}': {e}"))?;
    bytes
        .try_into()
        .map_err(|_| format!("{field}: expected 32 bytes (64 hex chars), got '{text}'"))
}

fn parse_program_entry(file: &Value, role: &str) -> Result<Option<AccountId>, String> {
    let entry = file.pointer(&format!("/programs/{role}"));
    let raw = match entry {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(id)) => id.trim(),
        Some(Value::Object(map)) => match map.get("id") {
            None | Some(Value::Null) => return Ok(None),
            Some(Value::String(id)) => id.trim(),
            Some(_) => return Err(format!("programs.{role}.id must be a string")),
        },
        Some(_) => return Err(format!("programs.{role} must be a string or object")),
    };
    if raw.is_empty() {
        return Ok(None);
    }
    parse_account_id(raw)
        .map(Some)
        .map_err(|e| format!("programs.{role}: {e}"))
}

/// Parse a network profile JSON document. Refuses profiles targeting another LEZ version.
pub fn parse_profile(text: &str, source: &str) -> Result<NetworkProfile, String> {
    let file: Value =
        serde_json::from_str(text).map_err(|e| format!("network profile {source}: {e}"))?;
    let text_field = |key: &str| {
        file.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };

    let lez_version = text_field("lez_version");
    if !lez_version.is_empty() && lez_version != LEZ_VERSION {
        return Err(format!(
            "network profile {source}: LEZ {lez_version} (this build speaks LEZ {LEZ_VERSION} only)"
        ));
    }

    let channel_id = text_field("channel_id")
        .trim_start_matches("0x")
        .trim_start_matches("0X")
        .to_lowercase();

    let zone_id = text_field("zone_id")
        .trim_start_matches("0x")
        .trim_start_matches("0X")
        .to_lowercase();
    if !zone_id.is_empty() {
        parse_hex32(&zone_id, "zone_id")?;
    }

    let wlez_program = match parse_program_entry(&file, "wlez_program")? {
        Some(id) => Some(id),
        None => parse_program_entry(&file, "wlez")?,
    };
    let token_program = match parse_program_entry(&file, "token")? {
        Some(id) => Some(id),
        None => parse_program_entry(&file, "token_program")?,
    };

    Ok(NetworkProfile {
        name: text_field("name"),
        lez_version: if lez_version.is_empty() {
            LEZ_VERSION.to_owned()
        } else {
            lez_version
        },
        rpc: text_field("rpc"),
        channel_id,
        zone_id,
        wlez_program,
        token_program,
        source: source.to_owned(),
    })
}

/// Built-in testnet profile (`networks/lez-testnet.json`).
pub fn builtin_testnet_profile() -> NetworkProfile {
    parse_profile(TESTNET_PROFILE_JSON, "built-in:lez-testnet")
        .expect("built-in lez-testnet profile must parse")
}

/// Built-in local profile (`networks/local.json`).
pub fn builtin_local_profile() -> NetworkProfile {
    parse_profile(LOCAL_PROFILE_JSON, "built-in:local").expect("built-in local profile must parse")
}

fn find_profile_file(filename: &str) -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("WLEZ_NETWORKS_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed).join(filename);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let cwd_candidate = PathBuf::from("networks").join(filename);
    if cwd_candidate.is_file() {
        return Some(cwd_candidate);
    }
    None
}

/// Load a named profile (`testnet`, `lez-testnet`, `local`) or a JSON profile file path.
///
/// For named profiles, prefers an edited `networks/<name>.json` on disk (in `WLEZ_NETWORKS_DIR`
/// or `./networks/`) so post-deploy edits to `wlez_program` take effect without recompiling,
/// falling back to the embedded JSON profile.
pub fn load_profile(spec: &str) -> Result<NetworkProfile, String> {
    let trimmed = spec.trim();
    match trimmed {
        "testnet" | "lez-testnet" => {
            if let Some(path) = find_profile_file("lez-testnet.json") {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                parse_profile(&text, &path.display().to_string())
            } else {
                Ok(builtin_testnet_profile())
            }
        }
        "local" => {
            if let Some(path) = find_profile_file("local.json") {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                parse_profile(&text, &path.display().to_string())
            } else {
                Ok(builtin_local_profile())
            }
        }
        "" => Err("--network cannot be empty (use testnet, local, or a profile JSON path)".into()),
        other => {
            let text = std::fs::read_to_string(other).map_err(|e| format!("{other}: {e}"))?;
            parse_profile(&text, other)
        }
    }
}

pub fn same_rpc(a: &str, b: &str) -> bool {
    a.trim()
        .trim_end_matches('/')
        .eq_ignore_ascii_case(b.trim().trim_end_matches('/'))
}

pub fn is_official_testnet_rpc(url: &str) -> bool {
    let official = builtin_testnet_profile().rpc;
    !url.trim().is_empty() && same_rpc(url, &official)
}

/// Resolve the effective zone ID pin for signing and `getZoneId` verification.
///
/// Fails closed when targeting the official testnet RPC without an explicit `--zone-id`.
pub fn resolve_zone_id(
    explicit: Option<&str>,
    profile: Option<&NetworkProfile>,
    rpc: &str,
    rpc_overridden: bool,
) -> Result<Option<[u8; 32]>, String> {
    if let Some(raw) = explicit {
        return parse_hex32(raw, "--zone-id").map(Some);
    }
    if let Some(p) = profile {
        if !rpc_overridden || same_rpc(rpc, &p.rpc) {
            return p.zone_id_bytes();
        }
    }
    if is_official_testnet_rpc(rpc) {
        return builtin_testnet_profile().zone_id_bytes();
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_builtin_testnet_and_local_profiles() {
        let testnet = builtin_testnet_profile();
        assert_eq!(testnet.name, "lez-testnet");
        assert_eq!(testnet.lez_version, "0.4.1");
        assert_eq!(testnet.rpc, "https://testnet.lez.logos.co");
        assert_eq!(
            testnet.channel_id,
            "0404040404040404040404040404040404040404040404040404040404040404"
        );
        assert_eq!(
            testnet.zone_id,
            "52a0e23142834d7fd34215a14622015982d3c0b2e5c0252a74addf9bb6671bcb"
        );
        assert!(testnet.zone_id_bytes().unwrap().is_some());
        assert_eq!(testnet.wlez_program, None);
        assert_eq!(
            testnet.token_program.map(|id| id.to_string()),
            Some("FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y".to_owned())
        );

        let local = builtin_local_profile();
        assert_eq!(local.name, "local");
        assert_eq!(local.lez_version, "0.4.1");
        assert_eq!(local.rpc, "http://127.0.0.1:3230");
        assert_eq!(local.zone_id_bytes().unwrap(), None);
        assert_eq!(local.wlez_program, None);
        assert_eq!(local.token_program, None);
    }

    #[test]
    fn loads_custom_profile_file_and_reads_wlez_program() {
        let wlez_id = AccountId::new([0x55; 32]);
        let token_id = AccountId::new([0x66; 32]);
        let zone = "ab".repeat(32);
        let json = format!(
            r#"{{
                "name": "custom-net",
                "lez_version": "0.4.1",
                "rpc": "http://127.0.0.1:4444",
                "zone_id": "0x{zone}",
                "programs": {{
                    "wlez_program": "{wlez_id}",
                    "token": "{token_id}"
                }}
            }}"#
        );

        let dir = std::env::temp_dir().join(format!(
            "wlez-profile-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("custom.json");
        std::fs::write(&path, json).unwrap();

        let loaded = load_profile(path.to_str().unwrap()).unwrap();
        assert_eq!(loaded.name, "custom-net");
        assert_eq!(loaded.rpc, "http://127.0.0.1:4444");
        assert_eq!(loaded.zone_id, zone);
        assert_eq!(loaded.zone_id_bytes().unwrap(), Some([0xab; 32]));
        assert_eq!(loaded.wlez_program, Some(wlez_id));
        assert_eq!(loaded.token_program, Some(token_id));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_wrong_lez_version_and_malformed_zone_or_program() {
        let wrong_ver = r#"{"name":"old","lez_version":"0.4.0","rpc":"http://127.0.0.1:3230"}"#;
        assert!(parse_profile(wrong_ver, "old")
            .unwrap_err()
            .contains("0.4.1 only"));

        let bad_zone = r#"{"lez_version":"0.4.1","zone_id":"abcd"}"#;
        assert!(parse_profile(bad_zone, "z")
            .unwrap_err()
            .contains("expected 32 bytes"));

        let bad_prog = r#"{"lez_version":"0.4.1","programs":{"wlez_program":"not-valid"}}"#;
        assert!(parse_profile(bad_prog, "p")
            .unwrap_err()
            .contains("programs.wlez_program"));
    }

    #[test]
    fn resolve_zone_id_respects_overrides_and_fails_closed_on_official_testnet() {
        let testnet = builtin_testnet_profile();
        let testnet_zone = testnet.zone_id_bytes().unwrap();

        // Profile pin applies when RPC is not overridden.
        assert_eq!(
            resolve_zone_id(None, Some(&testnet), &testnet.rpc, false).unwrap(),
            testnet_zone
        );

        // Overriding RPC away from testnet to loopback drops the testnet zone pin.
        assert_eq!(
            resolve_zone_id(None, Some(&testnet), "http://127.0.0.1:3230", true).unwrap(),
            None
        );

        // Targeting the official testnet RPC without a profile still pins testnet zone_id.
        assert_eq!(
            resolve_zone_id(None, None, "https://testnet.lez.logos.co/", true).unwrap(),
            testnet_zone
        );

        // Explicit --zone-id wins.
        let custom_hex = "11".repeat(32);
        assert_eq!(
            resolve_zone_id(Some(&custom_hex), Some(&testnet), &testnet.rpc, false).unwrap(),
            Some([0x11; 32])
        );
    }

    #[test]
    fn parses_base58_prefixed_and_hex_account_ids_and_refuses_private() {
        let id = AccountId::new([0x42; 32]);
        let b58 = id.to_string();
        let hex_str = hex::encode(id.value());

        assert_eq!(parse_account_id(&b58).unwrap(), id);
        assert_eq!(parse_account_id(&format!("Public/{b58}")).unwrap(), id);
        assert_eq!(parse_account_id(&hex_str).unwrap(), id);
        assert!(parse_account_id("not-an-account").is_err());
        assert!(parse_account_id(&format!("Private/{b58}"))
            .unwrap_err()
            .contains("private account"));
    }

    #[test]
    fn loads_named_profile_aliases_and_object_program_entries() {
        let t1 = load_profile("testnet").unwrap();
        let t2 = load_profile("lez-testnet").unwrap();
        assert_eq!(t1.rpc, "https://testnet.lez.logos.co");
        assert_eq!(t1.rpc, t2.rpc);
        assert_eq!(t1.zone_id, t2.zone_id);
        assert_eq!(
            t1.token_program.map(|id| id.to_string()),
            Some("FWX7CEBW3fkYDYgrJUVvuhDgEP1XEk7QmnVkAjAbaK2Y".to_owned())
        );

        let local = load_profile("local").unwrap();
        assert_eq!(local.rpc, "http://127.0.0.1:3230");

        assert!(load_profile("").is_err());
        assert!(load_profile("/nonexistent/wlez-profile.json").is_err());

        // Object-shaped program entries (`{"id": "..."}`) and alias keys (`wlez`, `token_program`).
        let wlez_id = AccountId::new([0x77; 32]);
        let token_id = AccountId::new([0x88; 32]);
        let obj_json = format!(
            r#"{{
                "name": "obj-net",
                "lez_version": "0.4.1",
                "rpc": "http://127.0.0.1:5555",
                "programs": {{
                    "wlez": {{ "id": "{wlez_id}" }},
                    "token_program": {{ "id": "{token_id}" }}
                }}
            }}"#
        );
        let parsed = parse_profile(&obj_json, "obj-net").unwrap();
        assert_eq!(parsed.wlez_program, Some(wlez_id));
        assert_eq!(parsed.token_program, Some(token_id));
    }
}
