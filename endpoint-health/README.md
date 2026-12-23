# Endpoint health

A MeshDesk plugin: a declarative package (`package/`) plus a Windows helper exe (`helper/`, `endpoint-health.exe`).

Build and test, from this folder:

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test -j 2

The MeshDesk crates come from the private `chrism544/nodeterm` repo by git tag; fetching needs git access to it.

## Signer pin

`signing/pins.txt` and `local_helper.signer_spki_sha256` in `package/manifest.json` hold a placeholder pin (64 zeros). Replace both when the code-signing certificate exists; a test keeps them equal.
