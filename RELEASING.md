# Releasing fazer.ai reader

How a release is built, checked and published, and what the in-app updater expects from it.

## Versioning

fazer.ai reader has its own [SemVer](https://semver.org/) line, starting at `0.1.0`. It does not follow Parrot's `YY.MM.N` versions. Every gate compares versions by SemVer (`isSemver` and `compareSemver` in `scripts/release/verify-updater.mjs`), so `0.1.0` is a valid first release: with no published release yet, GitHub answers `releases/latest` with 404 and the Publish release workflow lets it through.

## Feed

The app checks `https://github.com/fazer-ai/reader/releases/latest/download/latest.json` and installs only what is signed by the fazer.ai reader updater key (minisign key id `EAAD73EC5CF53D66`, public half in `src-tauri/tauri.conf.json` and pinned by the tests in `src-tauri/src/updates.rs`).

Installed apps fetch the feed and the installers anonymously, without a GitHub token or the browser's login. **While the repository is private, those downloads fail**, so a published release reaches no installed app. The repository stays private until launch and is made public by hand. The "Publish release" workflow refuses to publish while it is private.

Each platform in `latest.json` points at one installer, because updater 2.9.0 asks only for `{os}-{arch}`:

| Platform          | Installer                  |
| ----------------- | -------------------------- |
| `darwin-aarch64`  | `*_aarch64.app.tar.gz`     |
| `darwin-x86_64`   | `*_x86_64.app.tar.gz`      |
| `linux-x86_64`    | `*_amd64.AppImage`         |
| `linux-aarch64`   | `*_aarch64.AppImage`       |
| `windows-x86_64`  | `*_x64-setup.exe` (NSIS)   |
| `windows-aarch64` | `*_arm64-setup.exe` (NSIS) |

The table lives in `PLATFORM_ASSETS` in `scripts/release/verify-updater.mjs`. A `.deb` or `.rpm` install does not update itself: the app shows "Download Update" and opens the releases page (`update_install_mode` in `src-tauri/src/updates.rs`).

## Secrets

| Name                                                                                                                                                      | Used by                                                   | Required                                |
| --------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------- | --------------------------------------- |
| `TAURI_SIGNING_PRIVATE_KEY`                                                                                                                               | updater artifacts                                         | yes, the release fails without it       |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`                                                                                                                      | updater artifacts                                         | yes                                     |
| `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`                                                                                                         | macOS signing                                             | yes, the macOS build fails without them |
| `KEYCHAIN_PASSWORD`                                                                                                                                       | macOS signing (temporary keychain)                        | no, a random one is generated           |
| `APPLE_API_KEY`, `APPLE_API_ISSUER`, `APPLE_API_KEY_P8`                                                                                                   | macOS notarization (App Store Connect API key, preferred) | this set or the Apple ID set, complete  |
| `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID`                                                                                                             | macOS notarization (Apple ID, fallback)                   | this set or the API key set, complete   |
| `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_TENANT_ID` plus the variables `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`, `AZURE_SIGNING_PROFILE` | Windows signing (Azure Trusted Signing)                   | no                                      |

The updater key and its password are in the vault as `reader-updater-chave-privada` and `reader-updater-senha`. `TAURI_SIGNING_PRIVATE_KEY` holds the key file exactly as `tauri signer generate` writes it.

The Developer ID Application certificate belongs to the fazer.ai team (`383PAYQ97S`) and expires on 2028-01-01. Its .p12, the .p12 password and the App Store Connect API key (.p8) are attached to the vault item `reader-apple-developer-id`, together with the key ID and issuer ID. `APPLE_CERTIFICATE` is the .p12 in base64 and `APPLE_API_KEY_P8` is the .p8 file as Apple downloads it. The API key has the Developer role, which is the least that notarization accepts. The release requires them (`require-macos-signing`): a missing certificate or notarization credential fails the macOS build, and after the build the app must be signed by team `383PAYQ97S` (or the `APPLE_EXPECTED_TEAM_ID` variable), carry a stapled ticket (`xcrun stapler validate`) and pass Gatekeeper (`spctl --assess`), checked on the app inside each .dmg and updater archive. The .dmg is notarized and stapled on its own after the build, since Tauri notarizes the .app before it makes the disk image, and Gatekeeper must accept the .dmg too. The first notarizations of a new team can take hours, so the first signed build may wait on Apple before it finishes.

Without a Developer ID, the macOS app is signed ad hoc (`bundle.macOS.signingIdentity` is `"-"` in `tauri.conf.json`), so the bundle is sealed and a downloaded copy can be opened with "Open Anyway" in System Settings, Privacy & Security. An unsealed bundle is reported as damaged instead, with no way past it. When `APPLE_CERTIFICATE` is set, the build sets `APPLE_SIGNING_IDENTITY` to its Developer ID, which takes precedence over the config. `verify-bundle.ts` refuses any .app, .dmg or updater archive whose signature does not pass `codesign --verify --deep --strict`.

Only the release workflow passes secrets to the build. Test builds (`build-test.yml`, `pr-test-build.yml`) get no secrets, sign nothing and run with a read-only token.

Release jobs use the environment named by the `RELEASE_ENVIRONMENT` repository variable. It is empty for now because environments in a private repository need a paid GitHub plan. Once available, create a `release` environment limited to `main`, move the secrets into it and set the variable to `release`.

## Steps

1. Bump the version in `package.json`, `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json` and the app crate in `src-tauri/Cargo.lock` (the lint workflow checks the first three match, `tests/unit/appVersion.test.ts` checks all four) and merge to `main`.
2. Run the **Release** workflow on `main`. It:
   - reads the version and the commit SHA, and refuses a tag `v<version>` that already exists on another commit;
   - signs a probe with the updater key and verifies it against the public key in `tauri.conf.json` (Tauri CLI signs with a mismatched key and only warns);
   - creates a draft release targeting that exact SHA, refusing an existing release for the tag;
   - builds every platform from that SHA. tauri-action only builds: on Linux, `scripts/ci/tauri-linux.sh` repacks the AppImage without `libwayland-client.so` and with the notices of its libraries, then signs it again. Every final installer (DMG, `.app` and its updater archive, deb, rpm, AppImage, MSI, NSIS) passes `scripts/release/verify-bundle.ts`, and only then does the build upload, in this order: its source archives (named after what they hold, kept when already in the draft), a `<prefix>_sources.json` manifest mapping each installer to its sources, then the installers and their `.sig` files. See "Third-party sources" below;
   - in one job after every upload, makes `latest.json` from the uploaded assets, verifies each entry's installer type and signature against the uploaded bytes, and uploads it. If that job is rerun and the draft already has a `latest.json`, it regenerates the manifest with the same `pub_date`, and succeeds only when the bytes match and the installers verify.
3. Make the repository public, if it is not yet. This is a manual decision.
4. Run the **Publish release** workflow with the version. It:
   - refuses while the repository is private;
   - checks that the draft exists, targets an exact commit and has `latest.json`;
   - refuses a version that is not greater, by SemVer, than the current latest release, since publishing an older draft would move the feed backward;
   - downloads the draft's `latest.json` and the six installers it points at and verifies them again, right before publishing;
   - checks that every installer in the draft has the source assets it points at (`scripts/release/release-manifest.ts check`);
   - publishes the draft as the latest release;
   - downloads `latest.json` with no token, as an installed app would, and requires it to be byte for byte the manifest it just verified, then downloads the macOS archive anonymously, checks its signature and checks that every feed URL answers without a token.

Do not publish the draft from the GitHub UI: that skips the private-repository check and the smoke test.

If the smoke test fails, the release is already published: turn it back into a draft in the GitHub UI so installed apps stop seeing it, and find out why an anonymous client cannot download it.

## Third-party sources

Every installer carries eSpeak NG (GPL-3.0-or-later), and the AppImage carries LGPL libraries (GStreamer, WebKitGTK, GTK). Their exact sources go to the release next to the installers:

- `fazer-ai-reader_<version>_<target>_gpl-sources-<digest>.tar`: the eSpeak NG and pcaudiolib source archives of that build and the pinned source of the eSpeak NG data. `resources/espeak-ng/SOURCE.txt` in each installer points at it.
- `fazer-ai-reader_<version>_<target>_appimage-sources-<digest>.tar` (Linux): the Ubuntu source packages of every library in the AppImage. `usr/share/doc/fazer-ai-reader/appimage/LIBRARIES.txt` inside the AppImage points at it.
- `fazer-ai-reader_<version>_<target>_sources.json`: the build's target, the SHA-256 of each source archive, and, for each verified installer, its SHA-256 and the archives it points at.

The tar is packed reproducibly (`scripts/ci/pack-sources.ts`) before any notice is written, and the digest in the name is the tar's own SHA-256 (`scripts/ci/source-asset.ts`), so a rerun with the same sources makes the same bytes and the same name and keeps the asset already in the draft, after checking its SHA-256. A rerun with different bytes, a formula revision in `PROVENANCE.json` included, adds a new asset, never replacing one an installer points at. An asset with the right name and other bytes stops the upload. The uploader refuses to change a release that is not a draft, and the Release and Publish release workflows share one concurrency group per repository, so a build rerun cannot change a draft while it is being checked and published. The Release workflow ends with a `check-sources` job, and the Publish release workflow runs the same check before publishing: every target of the release matrix has a manifest with each installer format it builds, each installer matches a name only its target produces and is claimed by one manifest, every installer is fully uploaded and has the SHA-256 its manifest recorded (GitHub's asset digest), and every installer points at one GPL sources archive (and an AppImage at one AppImage sources archive) recorded in its own target's manifest and fully uploaded with the SHA-256 recorded there.

## Minimum macOS

The app supports macOS 13 (Ventura) on Apple Silicon and 13.4 on Intel. eSpeak NG and pcaudiolib come from Homebrew's Ventura bottles (`arm64_ventura`, `ventura`), not from the runner's own: on `macos-latest` those are built for macOS 26, so the app would declare a minimum its own binaries do not promise (0.1.0 to 0.1.3 shipped them; their eSpeak NG still ran on macOS 15 in the smoke test, since dyld does not refuse a newer `minos` by itself, only a missing symbol). `verify-bundle.ts` refuses a .app with any binary whose minimum macOS (LC_BUILD_VERSION) is newer than its `LSMinimumSystemVersion`.

## Intel Macs

Intel Macs get their own installer (`fazer.ai.reader_<version>_x64.dmg`, and `fazer.ai.reader_x86_64.app.tar.gz` for the updater as `darwin-x86_64` in `latest.json`), built on the `macos-15-intel` runner, so Homebrew gives x86_64 eSpeak NG and pcaudiolib and the smoke test runs natively. GitHub supports that image until about August 2027, after which this build needs another runner.

ort-sys 2.0.0-rc.11 has no prebuilt ONNX Runtime for `x86_64-apple-darwin`, and Microsoft publishes no Intel Mac build after 1.23. The Intel build links Microsoft's library from its NuGet package (`Microsoft.ML.OnnxRuntime`), pinned with its SHA-256 in `scripts/ci/onnxruntime-macos-x64.json` and fetched by `scripts/ci/onnxruntime-macos-x64.ts`. `tauri.macos-x64.conf.json` ships it in `Contents/Frameworks` and sets the minimum macOS to the library's own (13.4). Signed ad hoc, the hardened runtime refuses a library with no Team ID, so without a Developer ID the build adds `tauri.macos-x64-adhoc.conf.json`, which turns off library validation for this build only. With a Developer ID, the app and the library share the Team ID, and the normal entitlements apply. Moving ONNX Runtime on Apple Silicon does not move it on Intel: the Intel pin stays on 1.23.x unless the library is built from source.

## AppImage tools

tauri-bundler downloads AppRun, linuxdeploy and its plugins on every Linux build that has no copy in `~/.cache/tauri`, the gtk and gstreamer plugins from their `master` branch. `scripts/ci/tauri-linux.sh` first puts the versions pinned in `scripts/ci/appimage-tools.json` there (`scripts/ci/appimage-tools.ts`, checked by SHA-256), so the bundler downloads nothing. To move a pin, change its URL and digest together. A tauri CLI upgrade has to recheck `prepare_tools` in the bundler (file names and URLs), and `tests/unit/appimageTools.test.ts` fails until the CLI version there is updated.

## Caches

No release job restores or saves a cache (`cache-mode: none` on the release and publish workflows, and every cache step in `build.yml` is off when it signs). A test build of a pull request dispatched from `main` runs under `main`'s cache scope, so its caches cannot be trusted by a job that holds signing keys. `pr-test-build.yml` also runs with `cache-mode: none`.

## Rotating the updater key

**There is no tested transition path. Changing the updater key means every existing install must be reinstalled by hand.**

Installed builds trust only the public key they shipped with. A release signed with a new key is rejected by all of them, so they stop updating until the user downloads and installs a new build manually.

The pipeline cannot produce a transition build either: one that embeds the new public key but is signed with the old private key. The release probe and the manifest check both verify against the key in `tauri.conf.json`, so such a build fails the release. Supporting it would need a release mode that verifies with the previous public key while embedding the next one, and a test of an old build updating through it. Until that exists, rotate only when the key is compromised or lost:

1. Generate a new pair with `bun tauri signer generate`, store both halves in the vault and replace the `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` secrets.
2. Change `plugins.updater.pubkey` in `tauri.conf.json` and `PUBKEY` (and the key id in its test) in `src-tauri/src/updates.rs` together.
3. Release as usual and tell users that this version must be installed manually.

## Retired speech models

OpenAI shuts down `tts-1`, `tts-1-hd` and `gpt-4o-mini-tts` (with its dated snapshots) on 2027-01-06. The app knows this from one list, kept in two places that a test holds equal: `src-tauri/src/model_families/retired_models.rs` and `src/components/settings/models/retiredModels.ts`. Before the date, a saved server with one of these models shows a warning in the settings. From the date on, a 4xx from OpenAI for that model is shown as a plain sentence instead of the status code. A release cut after 2027-01-06 needs no change for this. When another provider announces a shutdown, add it to both lists with its date and source.

## Turning on the fazer.ai voice

Release builds hide the fazer.ai voice (its section in Settings, Models, its entry in the model selector and its account) while `RELEASE_ENABLED` in `src-tauri/src/hosted/mod.rs` is `false`. Debug builds always show it. On the day the gateway at `https://reader.fazer.ai` is live and answers sign-in, set `RELEASE_ENABLED` to `true`, merge, and cut a release as usual. That is the only change: the screen asks the backend (`hosted_voice_offered`) and the model list follows the same value.
