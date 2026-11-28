# Releasing fazer.ai reader

How a release is built, checked and published, and what the in-app updater expects from it.

## Feed

The app checks `https://github.com/fazer-ai/reader/releases/latest/download/latest.json` and installs only what is signed by the fazer.ai reader updater key (minisign key id `EAAD73EC5CF53D66`, public half in `src-tauri/tauri.conf.json` and pinned by the tests in `src-tauri/src/updates.rs`).

Installed apps fetch the feed and the installers anonymously, without a GitHub token or the browser's login. **While the repository is private, those downloads fail**, so a published release reaches no installed app. The repository stays private until launch and is made public by hand. The "Publish release" workflow refuses to publish while it is private.

Each platform in `latest.json` points at one installer, because updater 2.9.0 asks only for `{os}-{arch}`:

| Platform          | Installer                  |
| ----------------- | -------------------------- |
| `darwin-aarch64`  | `*_aarch64.app.tar.gz`     |
| `linux-x86_64`    | `*_amd64.AppImage`         |
| `linux-aarch64`   | `*_aarch64.AppImage`       |
| `windows-x86_64`  | `*_x64-setup.exe` (NSIS)   |
| `windows-aarch64` | `*_arm64-setup.exe` (NSIS) |

The table lives in `PLATFORM_ASSETS` in `scripts/release/verify-updater.mjs`. A `.deb` or `.rpm` install does not update itself: the app shows "Download Update" and opens the releases page (`update_install_mode` in `src-tauri/src/updates.rs`).

## Secrets

| Name                                                                                                                                                      | Used by                                 | Required                               |
| --------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- | -------------------------------------- |
| `TAURI_SIGNING_PRIVATE_KEY`                                                                                                                               | updater artifacts                       | yes, the release fails without it      |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`                                                                                                                      | updater artifacts                       | yes                                    |
| `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `KEYCHAIN_PASSWORD`                                                                                    | macOS signing                           | no, the build is unsigned without them |
| `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID`                                                                                                             | macOS notarization                      | no                                     |
| `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_TENANT_ID` plus the variables `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`, `AZURE_SIGNING_PROFILE` | Windows signing (Azure Trusted Signing) | no                                     |

The updater key and its password are in the vault as `reader-updater-chave-privada` and `reader-updater-senha`. `TAURI_SIGNING_PRIVATE_KEY` holds the key file exactly as `tauri signer generate` writes it.

Only the release workflow passes secrets to the build. Test builds (`build-test.yml`, `pr-test-build.yml`) get no secrets, sign nothing and run with a read-only token.

Release jobs use the environment named by the `RELEASE_ENVIRONMENT` repository variable. It is empty for now because environments in a private repository need a paid GitHub plan. Once available, create a `release` environment limited to `main`, move the secrets into it and set the variable to `release`.

## Steps

1. Bump the version in `package.json`, `src-tauri/Cargo.toml` and `src-tauri/tauri.conf.json` (the lint workflow checks they match) and merge to `main`.
2. Run the **Release** workflow on `main`. It:
   - reads the version and the commit SHA, and refuses a tag `v<version>` that already exists on another commit;
   - signs a probe with the updater key and verifies it against the public key in `tauri.conf.json` (Tauri CLI signs with a mismatched key and only warns);
   - creates a draft release targeting that exact SHA, refusing an existing release for the tag;
   - builds every platform from that SHA and uploads the installers and their `.sig` files to the draft (the Linux AppImage is repacked without `libwayland-client.so` and signed again before upload, by `scripts/ci/tauri-linux.sh`);
   - in one job after every upload, makes `latest.json` from the uploaded assets, verifies each entry's installer type and signature against the uploaded bytes, and uploads it.
3. Make the repository public, if it is not yet. This is a manual decision.
4. Run the **Publish release** workflow with the version. It refuses while the repository is private, checks that the draft exists, targets an exact commit and has `latest.json`, publishes it as the latest release, then downloads `latest.json` and an installer with no token and checks the signature, as an installed app would.

Do not publish the draft from the GitHub UI: that skips the private-repository check and the smoke test.

If the smoke test fails, the release is already published: turn it back into a draft in the GitHub UI so installed apps stop seeing it, and find out why an anonymous client cannot download it.

## Caches

No release job restores or saves a cache (`cache-mode: none` on the release and publish workflows, and every cache step in `build.yml` is off when it signs). A test build of a pull request dispatched from `main` runs under `main`'s cache scope, so its caches cannot be trusted by a job that holds signing keys. `pr-test-build.yml` also runs with `cache-mode: none`.

## Rotating the updater key

Generate a new pair, change `plugins.updater.pubkey` in `tauri.conf.json` and `PUBKEY` in `src-tauri/src/updates.rs` together, and update the secrets and the vault. Installed builds trust only the key they shipped with, so they must first update to a release signed with the old key that carries the new public key.
