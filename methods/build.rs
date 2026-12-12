// Native build by default. With RISC0_USE_DOCKER=1 both guests build in RISC Zero's pinned
// Docker builder, with the workspace root as the Docker context, so anyone gets the same ELFs
// and image IDs from this commit.
use std::{collections::HashMap, env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=RISC0_USE_DOCKER");
    println!("cargo:rerun-if-env-changed=RISC0_DOCKER_CONTAINER_TAG");
    let docker = env::var("RISC0_USE_DOCKER")
        .map(|v| !v.is_empty() && v != "0")
        .unwrap_or(false);
    if !docker {
        risc0_build::embed_methods();
        return;
    }
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .expect("workspace root");
    let options = || {
        let docker = risc0_build::DockerOptionsBuilder::default()
            .root_dir(root.clone())
            .build()
            .expect("DockerOptions");
        risc0_build::GuestOptionsBuilder::default()
            .use_docker(docker)
            .build()
            .expect("GuestOptions")
    };
    risc0_build::embed_methods_with_options(HashMap::from([
        ("wlez_guest", options()),
        ("token_guest", options()),
    ]));
}
