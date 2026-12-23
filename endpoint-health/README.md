# Endpoint health

A MeshDesk plugin: a declarative package (`package/`) plus a Windows helper exe (`helper/`, `endpoint-health.exe`).

Build and test, from this folder:

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test -j 2

The MeshDesk crates come from the private `chrism544/nodeterm` repo by git tag; fetching needs git access to it.

## Signer pin

`signing/pins.txt` and `local_helper.signer_spki_sha256` in `package/manifest.json` hold the pin of a **test** signing certificate, issued by `signing/test-root.cer` ("MeshDesk Plugins Test Root (TEST ONLY)", code signing only, valid to 2028-12-22; its private key was destroyed after issuing the one leaf, valid to 2027-12-23). A helper signed with it passes Windows trust only on a PC that has imported that root into CurrentUser\Root (TEST-PC, for Part C validation). Replace it through pin rotation (see `signing/README.md`) when the real code-signing certificate exists; a test keeps the two files equal.

## CI safety

CI runs on a persistent self-hosted runner and this repo is public. The workflow skips pull requests from forks. As a second guard, the repo owner should set Settings > Actions > "Require approval for all outside collaborators".
