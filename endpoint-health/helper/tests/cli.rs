//! The built exe's command line. Only modes that exit at once are run here.

use std::process::Command;

#[test]
fn cli_rejects_unknown_args() {
    let out = Command::new(env!("CARGO_BIN_EXE_endpoint-health"))
        .arg("--nope")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("usage: endpoint-health"), "{err}");
}
