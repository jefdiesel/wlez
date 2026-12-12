//! Local LEZ v0.4.1 standalone sequencer setup helper for `wlez-local-chain` and `e2e/wlez-e2e.sh`.

#[cfg(feature = "chain")]
use std::path::Path;

/// Creates a fresh sequencer home in `home` from LEZ's `local.json` (keys, a new channel, and
/// a fresh zone genesis), configured for local tests: 3 s blocks and no gossip.
#[cfg(feature = "chain")]
pub fn setup_home(home: &Path, local_json: &Path) {
    sequencer_service::SetupArgs {
        config: local_json.to_path_buf(),
        funding_public_key: "0101010101010101010101010101010101010101010101010101010101010100"
            .into(),
        create_channel: true,
    }
    .run(home)
    .expect("sequencer setup");
    let path = home.join("sequencer_config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("config")).expect("config json");
    config["block_create_timeout"] = serde_json::json!("3s");
    config["gossip"] = serde_json::Value::Null;
    if let Some(obj) = config.as_object_mut() {
        obj.remove("cross_zone");
    }
    std::fs::write(&path, serde_json::to_vec_pretty(&config).expect("json")).expect("write");
}
