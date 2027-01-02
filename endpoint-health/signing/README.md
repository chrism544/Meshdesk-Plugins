# Signing and publishing Endpoint health

Two keys are involved. Do not mix them up.

| Key | Signs | Lives |
| --- | --- | --- |
| Code-signing certificate (Authenticode) | `endpoint-health.exe` | CI secrets `EH_SIGNING_PFX` (base64) and `EH_SIGNING_PASSWORD` |
| Publisher key (Ed25519) | the package (`.meshdesk-plugin`) and `feed.json` | **Offline**, with the owner only. CI never sees it. |

Its public half is `publisher_key_id` in `package/manifest.json`.

The release workflow never passes the PFX password on a command line: it imports the PFX into the runner user's `Cert:\CurrentUser\My` (password as a SecureString), signs with `signtool sign /sha1 <thumbprint> /s My`, and removes the imported certificates and key afterwards. The PFX must hold exactly one certificate with a private key. If a certificate from the PFX is already in that store (for example left by a run that was killed), the Sign step fails rather than use or delete it; remove it by hand as the runner user with `Remove-Item Cert:\CurrentUser\My\<thumbprint> -DeleteKey` and rerun.

## Release flow

1. Bump the version in `package/manifest.json` and `helper/Cargo.toml` (they must match), refresh and commit `Cargo.lock` with the bump (CI builds with `--locked`), merge.
2. Push the tag `endpoint-health-v<version>` (for the failed-activation proof only: `endpoint-health-v<version>-broken.<N>`, with the same pre-release in both files). The `endpoint-health-release` workflow builds, signs, verifies the pin in `pins.txt` and creates a **draft** release with `endpoint-health.exe`.
3. On the owner's machine, with the tag checked out and `endpoint-health/` clean (`publish.ps1` refuses otherwise, since it packages the working tree), with the offline key and a `plugin-sign` built from the MeshDesk tag in use:

       pwsh scripts/publish.ps1 -Tag endpoint-health-v1.0.0 -Key <path\to\publisher.key> -PluginSign <path\to\plugin-sign.exe>

   `-MinMeshDesk 0.1.N` sets the oldest MeshDesk that may take the update (default 0.1.126). No release may name an older MeshDesk than 0.1.126, the first with the endpoint picker (MeshDesk #254): `feed.psm1` raises every release below it, old ones included. The script checks the exe signature and pin, downloads the current feed and refuses to build on it unless its signature checks with the publisher key, builds and signs the package and `feed.json`, runs `plugin-sign check` (must exit 0), uploads the package as `endpoint-health-<version>.meshdesk-plugin` (the suffix MeshDesk's "Choose package..." picker looks for; 1.0.0 went out as `.zip` and its feed entry keeps that URL), publishes the version release with `--latest=false`, then replaces `feed.json` and `feed.json.sig` on the fixed `endpoint-health-feed` release. A failure before that last step leaves the draft unpublished; a failed feed upload is covered under "If publish stops halfway".

   The very first publish, with no feed yet, needs `-FirstFeed`; it is refused once a feed exists. After a publisher-key rotation, add `-PreviousPublic <old public key>` once, so the current feed is checked with the key that signed it.

   A valid signature only proves the key signed the feed at some point, so the script also keeps a record of the last feed it published (sequence and SHA-256, in `%LOCALAPPDATA%\MeshDesk\plugin-publish\com.meshdesk.endpoint-health.json`, or `-StateFile`). It refuses a feed on the release that is older than, newer than, or different from that record. Before each feed upload it adds the new feed to the record as pending, so a feed whose upload failed and was finished by hand is recognised on the next run. On a machine with no record it trusts the current feed once and warns. Publish from one machine, or copy the record with you. `-FirstFeed` is also refused once any other `endpoint-health-v*` version is published.

The feed URL (in the manifest) is
`https://github.com/chrism544/Meshdesk-Plugins/releases/download/endpoint-health-feed/feed.json`.
The `.json` and `.sig` uploads are not atomic (`feed.json` goes first). A client that fetches in between sees a signature mismatch, rejects that feed and keeps its version until the next check.

## Key custody

- Create the key once, on an offline machine: `plugin-sign keygen --out publisher.key`. It prints the key id and the public key. The key cannot be recovered; keep two offline copies. Never put it in this repo, a CI secret or chat.
- `plugin-sign pubkey --key publisher.key` prints the id and public key again.
- `plugin-sign package` sets `publisher_key_id` in the packaged manifest from the key itself; the value in the source `manifest.json` is not checked.
- Enroll the public key in MeshDesk: Plugins dialog, install or import the package, and paste the public key when asked. Check its fingerprint with the owner by a second route.

## 30-day re-sign duty

A feed `expires` at most 30 days ahead; after that every user sees "feed stale". Re-sign at least every 30 days, even with no new release (put a recurring reminder on the owner). The owner's own calendar reminder is the primary safeguard. The daily `endpoint-health-feed-expiry` workflow is only a backstop: it opens an issue labelled `feed-expiry` when the live feed has 7 days or less left, has expired or cannot be read, and closes it once the feed is re-signed. It can miss: GitHub disables scheduled workflows after 60 days without repository activity, and it runs only while the self-hosted runner is online. It checks the expiry date only, not the feed's signature or integrity (`publish.ps1` verifies the signature when it builds on the feed).

To re-sign:

    pwsh scripts/publish.ps1 -ResignOnly -Key <publisher.key> -PluginSign <plugin-sign.exe>

It downloads the current feed, checks its signature with the publisher key (an expired but validly signed feed is accepted; anything else is refused), raises `sequence` by 1, sets a new expiry, signs, checks, and replaces `feed.json` and `feed.json.sig`. It builds nothing.

## Rotating the code-signing certificate (pin rotation)

From MeshDesk `docs/plugins/LOCAL-HELPERS.md`, "Rotating the signing certificate". The pin in `signing/pins.txt` and `local_helper.signer_spki_sha256` in `package/manifest.json` must stay equal (a test checks it).

1. Publish a plugin version whose manifest and `pins.txt` list the **old and the new** pin. The helper in it is still signed with the old certificate.
2. Ship the helper re-signed with the new certificate (CI secrets updated to the new PFX; the workflow checks the pin is listed).
3. Publish a version with only the new pin.

Get a pin with `scripts/spki.ps1 <exe or .cer>` (the SHA-256 of the leaf certificate's SubjectPublicKeyInfo). Each feed release carries the pins from `pins.txt`, and MeshDesk requires them to equal the package's pins.

Rotating the **publisher key** is a different procedure: sign the feed and package with the new key and point the feed's `rotation` at a proof from `plugin-sign rotate` (see MeshDesk `docs/plugins/UPDATES.md`). `publish.ps1` keeps an existing `rotation` entry in the feed; setting a new one is a manual edit to this process.

## Test CA path (O4)

Until the real certificate exists, a test certificate from an internal test CA can sign the exe:

1. Issue a code-signing certificate from the test CA, export a PFX, and set it as `EH_SIGNING_PFX` / `EH_SIGNING_PASSWORD` for a throwaway fork or a test run.
2. Put its pin (`scripts/spki.ps1 test.cer`) in **both** `signing/pins.txt` and the manifest, and build the package from that state.
3. The CI "Verify" step and `publish.ps1` step 2 need Windows to trust the chain: install the test CA root on the runner and on the owner's machine, or the signature status will not be `Valid`.
4. Test-signed builds are for the owner's own validation only (Part C). They may go out through the real feed while the plugin has no users, but must be replaced by a properly signed release (pin rotation, above) before anyone else installs it.

## If publish stops halfway

The version release is published first, then the feed.

- Version release published, feed not replaced: rerun the same `publish.ps1` command. The package upload uses `--clobber`, so the rerun replaces it.
- Feed release `endpoint-health-feed` exists with no assets at all (the first publish stopped between create and upload): rerun with `-FirstFeed`. The script refuses `-FirstFeed` if the release has any asset or this machine has a publish record, because restarting at sequence 1 makes clients reject the feed as a rollback and drops earlier releases.
- Feed upload failed: the script stops, keeps the signed and checked `feed.json` and `feed.json.sig` in its work folder, and prints the `gh release upload ... --clobber` command that finishes the job. Run that command; do not rerun the publish, because a half-replaced feed no longer verifies and the script refuses to build on it.
