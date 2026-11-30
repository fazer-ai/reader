<div align="center">

  <img src="src-tauri/icons/128x128@2x.png" alt="fazer.ai reader" width="120" />

# fazer.ai reader

**Desktop text-to-speech with a voice that runs on your computer by default.**

Select text, press a shortcut, and listen.

Supports 9 voice languages:<br/>
English (US & UK) · Spanish · French · Hindi · Italian · Japanese · Portuguese (Brazilian) · Chinese (Mandarin)

![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey)
![License](https://img.shields.io/badge/license-MIT-red)
![GitHub Downloads (all assets, all releases)](https://img.shields.io/github/downloads/fazer-ai/reader/total)
![Version](https://img.shields.io/badge/version-0.1.4-blue)

</div>

---

## What is fazer.ai reader?

fazer.ai reader reads selected text aloud from any app when you press a keyboard shortcut. The default voice runs on your computer with Kokoro-82M and works offline after a one-time download. No account is required.

fazer.ai forked Parrot and added **OpenAI-compatible server** support for speech, **LLM preprocessing** to rewrite text, a **Pronunciation dictionary** to set how words sound, and **Continue with a new selection** to pick what to hear next during playback. **fazer.ai voice** (coming soon) will run on fazer.ai servers and use your account minutes.

### How it works

1. **Select text** in any application
2. **Press the shortcut** (default: `Option+Space` on macOS, `Ctrl+Space` on Windows/Linux)
3. A small overlay appears while fazer.ai reader synthesizes and plays the audio
4. Press `Option+P` on macOS or `Alt+P` on Windows/Linux to pause/resume (all shortcuts are customizable)

## Installation

Get the installer for macOS (Apple Silicon, macOS 13 or later, or Intel, macOS 13.4 or later), Windows (x64 and ARM64), or Linux (x86_64 and ARM64) from the [latest release](https://github.com/fazer-ai/reader/releases/latest). Linux builds are available as AppImage, `.deb`, and `.rpm`.

On first use, the app downloads about 115 MB for the default model and its voices. Local playback works offline once the download is complete.

The app checks the fazer-ai/reader release feed. The macOS, Windows NSIS, and AppImage builds install updates in the app and accept only updates signed with the fazer.ai reader key. On `.deb` and `.rpm` installations, **Download Update** opens the release page. You can turn off **Check for Updates** in **Settings → Debug**.

## Features

- **Streaming playback:** Audio starts before the app finishes synthesizing the full text.
- **Speaking overlay:** A small overlay shows when a reading is in progress.
- **Reading history:** Browse, replay, copy, or delete past readings.
- **Custom shortcuts:** Set your shortcuts for reading aloud and pausing or resuming playback in **Settings → General**.
- **Interface languages:** The interface is available in 17 languages.
- **Continue with a new selection:** With this option enabled in **Settings → Advanced**, the app checks for a new selection when the last part starts and reads the new text next.
- **Pronunciation dictionary:** Set how a word should sound in **Settings → Pronunciation**. Rules apply to every voice.
- **LLM preprocessing:** In **Settings → Preprocessing**, configure a model to rewrite each passage before speech using a server that supports `POST /v1/chat/completions`.

## fazer.ai voice (coming soon)

The optional **fazer.ai voice** already appears in **Settings → Models**. The service is coming soon. It will use fazer.ai servers for more natural speech and require internet access. Kokoro is the free, offline default. Once the service launches, pick a voice there and select **Use this voice**.

### Signing in

Select **Sign in with your fazer.ai account** to open your browser. Sign in on the fazer.ai page, confirm the connection, and return to the app. You enter your password only in the browser. The system keychain keeps your sign-in. If it expires, the app asks you to sign in again. **Sign out** disconnects this computer and restores the local voice.

### Minutes

The screen shows minutes used and remaining, their source, and the renewal date. Minutes renew each calendar month or at the start of each paid period. Unused minutes expire at renewal.

If you run out, the app lets you know. You can subscribe or switch to the local voice. The app checks minutes before each reading, so running out won’t interrupt one already underway.

### Community credit

Pro members of the Lucas Moreira community receive monthly credit set by fazer.ai while their Pro subscription is active. If you also have the paid plan, you get whichever gives you more minutes.

### Paid plan

A monthly plan adds minutes of **fazer.ai voice**, with the current price and minutes on [fazer.ai/reader](https://fazer.ai/reader). **Subscribe** opens your browser to pay by card through Stripe. **Manage subscription** opens the provider’s page in your browser to change your card or cancel. Your balance updates automatically when you return to the app.

## Privacy

Your choice of voice and preprocessing determines where your reading text goes. It leaves your computer only when you choose remote speech or preprocessing.

- **Local voice:** Kokoro reads on your computer. With preprocessing off, your text stays there.
- **OpenAI-compatible server:** Text goes to the speech server you configure in **Settings → Models**. API keys travel outside your computer only over HTTPS.
- **fazer.ai voice:** When available, fazer.ai servers will turn text into audio. The account service records only the account, character count, audio duration in seconds, and date. It never stores or logs text or audio.
- **LLM preprocessing:** If enabled in **Settings → Preprocessing**, each passage goes to your configured model server before reading, whichever voice you use.

API keys and your sign-in stay in macOS Keychain, Windows Credential Manager, or Secret Service on Linux. Reading history stays on your computer. The local preprocessing cache holds up to 50 MB of rewritten passages and deletes entries after 30 days.

## Models

Kokoro-82M runs on the CPU without a GPU. The download includes an 88 MB ONNX model and 27 MB of voice files. Kokoro offers 54 voices across nine languages. The app picks a voice based on your language setting, or you can choose one in **Settings → General**.

Under **Settings → Models**, choose **OpenAI-compatible server** to use a speech server that implements `/v1/audio/speech`. The server can run on your computer or online.

### Voices

| Language               | Female Voices                                                              | Male Voices                                                |
| ---------------------- | -------------------------------------------------------------------------- | ---------------------------------------------------------- |
| English (US)           | Alloy, Aoede, Bella, Heart, Jessica, Kore, Nicole, Nova, River, Sarah, Sky | Adam, Echo, Eric, Fenrir, Liam, Michael, Onyx, Puck, Santa |
| English (UK)           | Alice, Emma, Isabella, Lily                                                | Daniel, Fable, George, Lewis                               |
| Spanish                | Dora                                                                       | Alex, Santa                                                |
| French                 | Siwis                                                                      | -                                                          |
| Hindi                  | Alpha, Beta                                                                | Omega, Psi                                                 |
| Italian                | Sara                                                                       | Nicola                                                     |
| Japanese               | Alpha, Gongitsune, Nezumi, Tebukuro                                        | Kumo                                                       |
| Portuguese (Brazilian) | Dora                                                                       | Alex, Santa                                                |
| Chinese (Mandarin)     | Xiaobei, Xiaoni, Xiaoxiao, Xiaoyi                                          | Yunjian, Yunxi, Yunxia, Yunyang                            |

## Keyboard Shortcuts

All shortcuts are fully customizable in **Settings → General**.

| Action                  | macOS          | Windows / Linux |
| ----------------------- | -------------- | --------------- |
| Speak selected text     | `Option+Space` | `Ctrl+Space`    |
| Pause / resume playback | `Option+P`     | `Alt+P`         |
| Open settings           | `Cmd+,`        | `Ctrl+,`        |
| Open debug panel        | `Cmd+Shift+D`  | `Ctrl+Shift+D`  |

The pause/resume shortcut is only active while fazer.ai reader is playing. It can be customized or disabled in **Settings → General**.

## Settings Overview

| Category               | Options                                                                                                              |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------- |
| **General**            | Shortcuts, TTS language, voice, output device, audio feedback                                                        |
| **Models**             | Download, switch, and delete TTS models, configure an OpenAI-compatible speech server, sign in to the fazer.ai voice |
| **Preprocessing**      | OpenAI-compatible server, model, API key, preprocessing cache                                                        |
| **Pronunciation**      | Rules for how words are read aloud                                                                                   |
| **Advanced → App**     | Start hidden, autostart, tray icon, overlay position, model unload timeout, keyboard implementation                  |
| **Advanced → Speech**  | Playback speed, fast first response                                                                                  |
| **Advanced → History** | Entry limit, auto-delete period                                                                                      |
| **History**            | Browse, replay, copy, and delete past utterances                                                                     |
| **Debug**              | Log level, diagnostics                                                                                               |

## Linux Notes

### Text Input Tools

For reliable text pasting on Linux, install the appropriate tool for your display server:

| Display Server | Recommended | Install                    |
| -------------- | ----------- | -------------------------- |
| X11            | `xdotool`   | `sudo apt install xdotool` |
| Wayland        | `wtype`     | `sudo apt install wtype`   |
| Both           | `dotool`    | `sudo apt install dotool`  |

`dotool` requires adding your user to the `input` group: `sudo usermod -aG input $USER` (log out and back in after).

### Global Shortcuts on Wayland

fazer.ai reader's built-in global shortcut capture has limited support on Wayland. The recommended approach is to configure your desktop environment or window manager to send fazer.ai reader a signal instead (see [Unix Signal Control](#unix-signal-control) below).

**GNOME:**

1. Open **Settings > Keyboard > Keyboard Shortcuts > Custom Shortcuts**
2. Add a new shortcut with the command `pkill -USR2 -n fazer-ai-reader`

**KDE Plasma:**

1. Open **System Settings > Shortcuts > Custom Shortcuts**
2. Create a new **Command/URL** shortcut with `pkill -USR2 -n fazer-ai-reader`

**Sway / i3:**

```ini
bindsym $mod+o exec pkill -USR2 -n fazer-ai-reader
```

**Hyprland:**

```ini
bind = $mainMod, O, exec, pkill -USR2 -n fazer-ai-reader
```

### Unix Signal Control

You can also send signals directly to the fazer.ai reader process, useful for hotkey daemons that manage their own keybindings:

| Signal    | Action     |
| --------- | ---------- |
| `SIGUSR1` | Toggle TTS |
| `SIGUSR2` | Toggle TTS |

```sh
pkill -USR2 -n fazer-ai-reader   # toggle TTS
```

### Other Linux Notes

- The speaking overlay is disabled by default on Linux (`Overlay Position: None`) because some compositors treat it as the active window and steal focus.
- If the app fails to start, try setting `WEBKIT_DISABLE_DMABUF_RENDERER=1`.
- If you see `error while loading shared libraries: libgtk-layer-shell.so.0`, install the runtime package:

  | Distro        | Package               | Command                                |
  | ------------- | --------------------- | -------------------------------------- |
  | Ubuntu/Debian | `libgtk-layer-shell0` | `sudo apt install libgtk-layer-shell0` |
  | Fedora/RHEL   | `gtk-layer-shell`     | `sudo dnf install gtk-layer-shell`     |
  | Arch          | `gtk-layer-shell`     | `sudo pacman -S gtk-layer-shell`       |

## Building from Source

**Prerequisites:** [Rust](https://rustup.rs/) (latest stable), [Bun](https://bun.sh/)

```sh
# Clone the repository
git clone https://github.com/fazer-ai/reader
cd reader

# Install frontend dependencies
bun install

# Run in development mode
bun run tauri dev

# Build a release binary
bun run tauri build
```

> On macOS, if you hit a CMake error:
>
> ```sh
> CMAKE_POLICY_VERSION_MINIMUM=3.5 bun run tauri dev
> ```

## Architecture

fazer.ai reader is built with [Tauri 2](https://tauri.app/), a Rust backend with a React/TypeScript frontend. The entire synthesis and audio pipeline runs in Rust, which keeps CPU and memory usage low even during continuous playback.

```
src-tauri/src/
├── managers/
│   ├── tts.rs          # Streaming TTS synthesis and audio playback
│   ├── model.rs        # Model download, extraction, and lifecycle
│   └── history.rs      # Utterance storage and retention
├── audio_toolkit/      # Audio device enumeration and resampling
├── commands/           # Tauri IPC handlers (frontend ↔ backend)
├── settings.rs         # Persistent settings with serde
├── shortcut/           # Global hotkey capture (Tauri + HandyKeys backends)
└── overlay.rs          # Floating speaking indicator window

src/
├── components/settings/   # Settings UI (35+ components)
├── overlay/               # Speaking overlay window
└── stores/settingsStore.ts  # Zustand state management
```

**Key dependencies:** vendored `tts-rs` (Kokoro TTS, in `src-tauri/crates/tts-rs`), `rodio` (audio playback), `cpal` (audio devices), `tauri-specta` (type-safe IPC)

## Acknowledgments

fazer.ai reader is a fork of [Parrot](https://github.com/rishiskhare/parrot) by [Rishi Khare](https://github.com/rishiskhare), released under the MIT License.

Parrot is a fork of [Handy](https://github.com/cjpais/Handy) by [CJ Pais](https://github.com/cjpais), released under the MIT License. The original project provided the Tauri architecture, audio pipeline, and UI foundation that made Parrot possible.

TTS synthesis is powered by [Kokoro-82M](https://huggingface.co/hexgrad/Kokoro-82M) via [tts-rs](https://github.com/rishiskhare/tts-rs).

## License

MIT. See [LICENSE](LICENSE) for full text.

fazer.ai reader is a derivative work of [Parrot](https://github.com/rishiskhare/parrot) (© 2026 Rishi Khare), and Parrot of [Handy](https://github.com/cjpais/Handy) (© 2025 CJ Pais). All are distributed under the MIT License.

## Third-party software

The MIT License above covers the fazer.ai reader source code. The installers also carry third-party components under their own licenses. Every build, local or CI, generates `resources/THIRD-PARTY-NOTICES.txt` with the license and notice texts of what it ships ([`scripts/licenses/third-party-notices.ts`](scripts/licenses/third-party-notices.ts), run by `tauri build`).

| Component                                                        | What ships                                                                 | Version                                                                                                                                    | License                                                                                                                       | Source                                                                                  |
| ---------------------------------------------------------------- | -------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| [eSpeak NG](https://github.com/espeak-ng/espeak-ng)              | `espeak-ng` and `libespeak-ng` in `resources/espeak-ng/`                   | macOS: the Homebrew keg at build time. Linux: the Ubuntu 24.04 package. Windows: 1.51, official MSI pinned by checksum                     | GPL-3.0-or-later, with small parts under BSD-2-Clause, the Unicode data license and Apache-2.0                                | exact archives attached to each release, see below                                      |
| eSpeak NG data                                                   | `resources/espeak-ng-data/`, tracked in this repository                    | 1.52.0, byte-identical to the Homebrew bottle ([`licenses/espeak-ng-data/`](licenses/espeak-ng-data/))                                     | GPL-3.0-or-later                                                                                                              | [1.52.0 source](https://github.com/espeak-ng/espeak-ng/archive/refs/tags/1.52.0.tar.gz) |
| [pcaudiolib](https://github.com/espeak-ng/pcaudiolib)            | `libpcaudio` in `resources/espeak-ng/` (macOS and Linux)                   | macOS: the Homebrew keg. Linux: the Ubuntu 24.04 package                                                                                   | GPL-3.0-or-later                                                                                                              | exact archives attached to each release                                                 |
| GStreamer, WebKitGTK, GTK and their dependencies (AppImage only) | the libraries and GStreamer plugins linuxdeploy copies into the AppImage   | the Ubuntu 24.04 packages at build time, listed in `usr/share/doc/fazer-ai-reader/appimage/LIBRARIES.txt` inside the AppImage              | mostly LGPL-2.1-or-later, each package's terms in `copyright/` next to that file                                              | exact Ubuntu source packages attached to each release                                   |
| ONNX Runtime                                                     | statically linked through the [`ort`](https://github.com/pykeio/ort) crate | the version `ort-sys` links per target (1.23.2 today), license and third-party notices in [`licenses/onnxruntime/`](licenses/onnxruntime/) | MIT                                                                                                                           | microsoft/onnxruntime                                                                   |
| Rust crates                                                      | compiled into the app binary                                               | `src-tauri/Cargo.lock`                                                                                                                     | mostly MIT and Apache-2.0. The unmodified MPL-2.0 crates are listed in `THIRD-PARTY-NOTICES.txt` with version and source link | crates.io                                                                               |
| npm packages                                                     | bundled into the interface                                                 | `bun.lock`                                                                                                                                 | MIT, ISC and Apache-2.0                                                                                                       | npm                                                                                     |

Downloaded on first use, not inside the installers:

| Component                                                                                                 | File                                                                                                                                                                 | License    | Source                                                                                    |
| --------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- | ----------------------------------------------------------------------------------------- |
| [Kokoro-82M](https://huggingface.co/hexgrad/Kokoro-82M) model                                             | `kokoro-quant-convinteger.onnx`, quantized ONNX export by [taylorchu/kokoro-onnx](https://github.com/taylorchu/kokoro-onnx) v0.2.0 (MIT)                             | Apache-2.0 | [hexgrad/Kokoro-82M](https://huggingface.co/hexgrad/Kokoro-82M)                           |
| Kokoro voices                                                                                             | `voices-v1.0.bin` from [thewh1teagle/kokoro-onnx](https://github.com/thewh1teagle/kokoro-onnx) model-files-v1.0 (MIT)                                                | Apache-2.0 | [hexgrad/Kokoro-82M](https://huggingface.co/hexgrad/Kokoro-82M)                           |
| [Canora Portuguese](https://huggingface.co/empiriolabsai/canora-portuguese) model and voices, when picked | `model.onnx`, `config.json` and the voices beatriz and rafael at revision `31b9c7c`, by EmpirioLabs.ai LLC (also the source of the phoneme rules ported in `tts-rs`) | Apache-2.0 | [empiriolabsai/canora-portuguese](https://huggingface.co/empiriolabsai/canora-portuguese) |

**eSpeak NG and pcaudiolib.** fazer.ai reader runs `espeak-ng` as a separate program to turn text into phonemes and does not link it into the app. Its source code is not modified. On macOS and Linux the build rewrites the library search path of the binaries (`install_name_tool`, `patchelf`) so they load the libraries next to them.

The CI build records where each copied file came from before touching it ([`scripts/ci/espeak-provenance.ts`](scripts/ci/espeak-provenance.ts)): the Homebrew keg and formula, the Debian package and its exact source package (distro revision included), or the pinned MSI. Packaging fails when that does not close. Every installer then has the GPL texts (`COPYING`, `COPYING.pcaudiolib`), the other eSpeak NG license texts, a `SOURCE.txt` and a `PROVENANCE.json` in `resources/espeak-ng/`. The exact source archives (the upstream tarball, and on Linux the Ubuntu source package with its patches) are downloaded and checked by digest ([`.github/actions/gpl-sources`](.github/actions/gpl-sources/action.yml)) and attached to the release as one `fazer-ai-reader_<version>_<target>_gpl-sources-<digest>.tar` asset per build, named after its own SHA-256, which also holds the pinned source of the eSpeak NG data. `SOURCE.txt` points at that asset. The AppImage gets the same treatment for the libraries linuxdeploy copies into it ([`scripts/ci/appimage-licenses.ts`](scripts/ci/appimage-licenses.ts), `appimage-sources-<digest>.tar` asset). Nothing is uploaded until every final installer of the build (DMG and app, deb, rpm and AppImage, MSI and NSIS) passes [`scripts/release/verify-bundle.ts`](scripts/release/verify-bundle.ts): the notices are in it, `SOURCE.txt` points at this build's asset and the asset holds every source with the right digest, the data matches its provenance, and the packaged `espeak-ng` runs.
