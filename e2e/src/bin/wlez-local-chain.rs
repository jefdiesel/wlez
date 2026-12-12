//! `wlez-local-chain <dir> <port> <local.json>`: boots a fresh standalone LEZ v0.4.1 sequencer
//! serving JSON-RPC on `127.0.0.1:<port>` until stopped. Set `RISC0_DEV_MODE=1` for dev-mode
//! receipts during local e2e runs.

use std::path::PathBuf;

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, dir, port, local] = args.as_slice() else {
        eprintln!("usage: wlez-local-chain <dir> <port> <local.json>");
        std::process::exit(2);
    };
    let port: u16 = port.parse().expect("port");
    let home = PathBuf::from(dir).join("seq");
    wlez_e2e::setup_home(&home, &PathBuf::from(local));
    let config = sequencer_service::SequencerConfig::from_path(&home.join("sequencer_config.json"))
        .expect("config");
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let handle = sequencer_service::run(config, addr)
        .await
        .expect("sequencer starts");
    println!("ready http://127.0.0.1:{port}");
    tokio::signal::ctrl_c().await.ok();
    handle.shutdown().await;
}
