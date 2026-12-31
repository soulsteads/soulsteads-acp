#![cfg(feature = "network")]

#[test]
fn routed_transports_and_peer_tasks() {
    let status = std::process::Command::new("python3")
        .args([
            "-B",
            "tests/service.py",
            env!("CARGO_BIN_EXE_soulsteads-acp"),
        ])
        .status()
        .expect("python3 is required for the service fixture");
    assert!(status.success());
}
