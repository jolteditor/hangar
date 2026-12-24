//! Makes the code of containerd's interfaces for storage plugins, from its own descriptions of them.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo::rerun-if-changed=proto");
    let files = protox::compile(["services/content/v1/content.proto", "services/snapshots/v1/snapshots.proto"], ["proto"])?;
    tonic_prost_build::configure().build_client(false).compile_fds(files)?;
    Ok(())
}
