<p align="center">
  <img src="assets/icons/rustudio-256.png" width="128" alt="rustudio icon">
</p>

<h1 align="center">rustudio</h1>

<p align="center">
  <a href="https://web.rustudio.org"><img src="https://img.shields.io/badge/Web-web.rustudio.org-26bdfd?logo=webassembly&logoColor=white" alt="Open Rustudio Web"></a>
  <a href="https://web.rustudio.org/mobile"><img src="https://img.shields.io/badge/Mobile-Android%20%26%20iOS-3DDC84?logo=android&logoColor=white" alt="Download Rustudio for Android and iOS"></a>
  <a href="https://discord.gg/pdVZpADpWr"><img src="https://img.shields.io/badge/Discord-join%20the%20server-5865F2?logo=discord&logoColor=white" alt="Join the rustudio Discord"></a>
  <a href="https://ko-fi.com/beebit"><img src="https://img.shields.io/badge/Ko--fi-support%20rustudio-FF5E5B?logo=ko-fi&logoColor=white" alt="Support rustudio on Ko-fi"></a>
</p>

**A native Linux, Windows, macOS, Android, iOS & Web Roblox Studio, written in Rust.** Open, edit and save
Roblox places, press Play and run them with real Luau, physics, characters
and GUIs, without Wine.

> **Official repository:** [github.com/rustudio-org/rustudio](https://github.com/rustudio-org/rustudio) is the only official source and release page for rustudio. Official mobile builds (Android & iOS) are also linked from [web.rustudio.org/mobile](https://web.rustudio.org/mobile), and the browser build runs at [web.rustudio.org](https://web.rustudio.org). Forks and redistributed builds must comply with the [GPL-3.0 license](LICENSE), preserve copyright attribution, and state any modifications.

![Editing a place in rustudio](docs/images/editor.png)

![Playing a test place in rustudio](docs/images/play-mode.png)

![The rustudio home screen](docs/images/home.png)

> This project is still early, so please please help!! Contributions are super welcome. Come hang out, ask for help or report bugs on the [Discord](https://discord.gg/pdVZpADpWr), or support development on [Ko-fi](https://ko-fi.com/beebit).

## Features

- **Editor:** Explorer, Properties, Output, Asset Manager, move/scale/rotate
  tools, native 2D `ScreenGui` editing gizmos, Animation Editor (with Split
  View), terrain brushes, pop-out panels, Command Palette, Auto-Recovery,
  undo/redo, cross-platform Roblox Studio clipboard interop, and Studio's menus
  and shortcuts.
- **Script Editor:** syntax highlighting, Roblox Studio Code Assist
  autocomplete (`Alt+\`), optional Vim mode, and a live Luau Bytecode &
  Native CodeGen inspector.
- **Mobile & Touch:** official native Android and iOS apps plus a touch-ready
  Web UI, with a dedicated Mobile UI, Virtual Cursor (Box & Full-Screen
  Trackpad modes), floating Virtual Keyboard, two-gizmo & pinch-to-scale touch
  editing, and USB/Bluetooth keyboard and mouse support.
- **Files & File Sync:** `.rbxl` / `.rbxlx` places, `.rbxm` / `.rbxmx` models,
  FBX/OBJ import, Rojo/Argon-style project folders (`File > Save as Project Folder…`),
  and live Rojo/Argon File Sync (including in Team Create sessions).
- **Export** — Select one or more objects and choose **File > Export Model and Assets (.zip)**.
  The ZIP contains `model.rbxm`, available media grouped by type, and a
  `manifest.json` mapping properties to files or download errors. The model keeps
  its original asset references. For individual files, right-click an instance
  in Explorer and open **Save / Export**. Media stays in its original format.
- **Play, Multi-Client & Server Authority:** Play / Run with separate server
  and client, **Server & Clients** local multi-client playtesting (`0–8`
  simulated players), **Server Authority** (60 Hz fixed simulation, client
  prediction, rollback, and instance stitching), Device Simulator, remotes,
  physics following Studio's solver, R15/R6 characters, sounds, tweens, 2D and
  3D GUIs, and teleports between places of the same experience.
- **Luau:** the real Luau VM with most of the engine API real games use
  ([what's missing](docs/ENGINE-GAPS.md)).
- **Rendering:** wgpu (Vulkan, Metal, DX12, OpenGL/GLES, WebGPU/WebGL2), with
  lighting, cached local-light shadows, sky, atmosphere, Fire/Smoke/particles,
  materials, meshes, and terrain tuned against Studio.
- **Plugins, Addons & Toolbox:** Studio plugins run in the editor (local or
  from the Creator Store, with two-way Roblox cloud plugin sync and Web
  support), a built-in Addons & Themes system (Studio Dark/Light, Catppuccin
  Mocha, One Dark, Rosé Pine, Monokai, High Contrast, Retro 2013, Modern &
  Classic Studio Icon packs, Modern Color Picker, and custom Luau/declarative
  addons), and Toolbox search for the Creator Store and your inventory.
- **Roblox account & Team Create:** open, save and publish places (including
  sub-places), load assets and avatars, use DataStores, and join live Team
  Create with two-way 3D comments (`AnnotationsService`, `C`).
- **AI Assistant & MCP server:** built-in AI Assistant (Roblox Studio Assistant
  and BYOK providers), plus an MCP server so external AI agents can read and
  edit an open place, run Luau, inspect bytecode, capture profiles, upload
  assets, press Play and send input (`rustudio mcp`).
- **Profiler:** MicroProfiler window (`Ctrl+F6`), Pixel Path Inspector (GPU
  passes, 3D ray stack, and 2D GUI inspection), and command-line captures
  ([docs/PROFILING.md](docs/PROFILING.md)).

## Install

Download the latest build from the
[releases page](https://github.com/rustudio-org/rustudio/releases) (or
[web.rustudio.org/mobile](https://web.rustudio.org/mobile) for Android & iOS):

- **Linux (x86_64 & ARM64):** extract the archive for your architecture and run `./install.sh`. It installs
  into `~/.local` and adds rustudio to your app launcher. Run it again from a
  newer archive to upgrade; `./install.sh --uninstall` removes it.
- **Windows (x64):** extract the ZIP and double-click `install.cmd` (no admin
  rights needed), or run `rustudio.exe` directly as a portable copy.
  `uninstall.cmd` in the install folder removes it.
- **macOS 11+ (Apple Silicon and Intel):** unzip, move `rustudio.app` to
  Applications, and the first time right-click it > **Open** (ad-hoc signed,
  not notarized).
- **Android (9+):** download the APK from
  [web.rustudio.org/mobile](https://web.rustudio.org/mobile) or GitHub Releases
  — `rustudio-*-arm64-v8a.apk` for most 64-bit phones and tablets
  (`armeabi-v7a` for 32-bit ARM devices, `x86_64` for emulators/Chromebooks).
  Future updates install in-app.
- **iOS / iPadOS (16+):** download `rustudio-*-ios.ipa` (ad-hoc signed, no JIT
  required) from [web.rustudio.org/mobile](https://web.rustudio.org/mobile) or
  GitHub Releases and sideload it with SideStore, AltStore, Sideloadly, KSign,
  or Feather.
- **Web (desktop & mobile browsers):** try it at
  [web.rustudio.org](https://web.rustudio.org), or download `rustudio-web.tar.gz`
  and run `./start.sh` to self-host ([docs/WEB.md](docs/WEB.md)).

Uninstalling keeps your projects, settings, sign-in and downloaded content.
Downloaded desktop and Android builds check for updates on start (verified
against SHA-256 checksums); set `RUSTUDIO_NO_UPDATE_CHECK=1` to turn that off.

### Build from source

You need Rust 1.95 or newer and a GPU with Vulkan or OpenGL (Metal on macOS).
On Debian/Ubuntu, install `pkg-config`, `libasound2-dev`, and `libudev-dev`.

```sh
git clone https://github.com/rustudio-org/rustudio
cd rustudio
cargo build --release
./target/release/rustudio --demo           # sample scene
./target/release/rustudio my_place.rbxl    # open a place
```

- **Linux:** `./install.sh` builds and installs for your user (`--no-build`
  installs an existing `target/release/rustudio`; `--help` for more).
- **macOS:** `tools/macos/bundle.sh` builds `rustudio.app` (`--universal` for
  Apple Silicon + Intel).
- **Android:** `tools/android/build-apk.sh` builds a signed APK using Android
  SDK 35, NDK 27, and JDK 17 (no Gradle required; supports `--arm64`,
  `--arm32`, `--x86_64`, `--universal`).
- **iOS:** `tools/ios/bundle.sh` builds `rustudio-*-ios.ipa` on macOS with
  Xcode and XcodeGen (`--sim` for the iOS Simulator).
- **Web:** see [docs/WEB.md](docs/WEB.md) (`wasi-sdk` + `trunk`).
- **Standalone player:** not included in release downloads; build it with
  `cargo build -p rustudio-player`.

### Studio content

On first launch rustudio downloads Roblox Studio's built-in content (default
characters, player scripts, fonts, textures, sounds; about 60 MB) from
Roblox's CDN. Run `rustudio --install-studio-content` to fetch or update it
ahead of time. If you already have Studio installed (e.g. through
[Vinegar](https://vinegarhq.org), or `RobloxStudio.app` on a Mac), rustudio
can use that instead:

```sh
export RUSTUDIO_STUDIO_DIR=~/.var/app/org.vinegarhq.Vinegar/data/vinegar/versions/version-XXXX
```

## Platforms

| Platform | Status |
|---|---|
| Linux x86_64 (Wayland or X11) | Supported |
| Linux ARM64 (Wayland or X11) | Supported (CI-built & packaged) |
| Windows x86_64 (MSVC) | Supported (tested on Windows 11) |
| macOS 11+ (Apple Silicon and Intel) | Supported (universal `.app`, tested on Apple Silicon) |
| Android 9+ (ARM64, ARM32, x86_64) | Supported (native APK via [Releases](https://github.com/rustudio-org/rustudio/releases) & [web.rustudio.org/mobile](https://web.rustudio.org/mobile), in-app updates) |
| iOS / iPadOS 16+ | Supported (sideloadable `.ipa`, CI-built, no JIT required) |
| Web (WASM — WebGPU / WebGL2) | Supported ([web.rustudio.org](https://web.rustudio.org) & self-hosted; desktop + mobile browsers) |

CI builds and tests on Linux (x86_64 and ARM64), Windows, macOS (Apple Silicon and Intel), iOS, Android, and Web (`wasm32`).

- **Windows:** data and caches live in `%LOCALAPPDATA%\rustudio`, settings
  in `%APPDATA%\rustudio`. Video playback is off. Requires the Microsoft
  Visual C++ 2015–2022 Redistributable (x64) if not already installed.
- **macOS:** data and settings live in `~/Library/Application Support/rustudio`,
  caches in `~/Library/Caches/rustudio`. Shortcuts follow Studio for Mac.
  Video playback needs `brew install libvpx opus`.
- **Android:** supports Vulkan and OpenGL ES 3, in-app APK updates, SAF file
  saving, and hardware USB/Bluetooth keyboards and mice.
- **iOS / iPadOS:** sideloadable universal `.ipa` with Files/Share Sheet
  import, hardware keyboard support, and background Team Create keepalive.

## Signing in

Everything above works signed out. To open your own places or private
assets, use the account button at the top right and choose **Sign in with
your browser**, or paste your `.ROBLOSECURITY` cookie. On desktop, rustudio
keeps the session in your system keyring (the Keychain on macOS); on hosted
[web.rustudio.org](https://web.rustudio.org), sign in with `.ROBLOSECURITY`
(stored locally in browser storage). See [docs/AUTH.md](docs/AUTH.md) and
[docs/WEB.md](docs/WEB.md).

## Docs

- [WEB.md](docs/WEB.md): browser build (WASM), self-hosting, and `web.rustudio.org` architecture
- [DEVELOPING.md](docs/DEVELOPING.md): workspace layout, command-line options and tests
- [AUTH.md](docs/AUTH.md): Roblox sign-in, session storage, and publishing
- [MECHANICS.md](docs/MECHANICS.md): every tuning number and where it comes from
- [ENGINE-GAPS.md](docs/ENGINE-GAPS.md): engine API that's still missing
- [TEAMCREATE.md](docs/TEAMCREATE.md): Team Create
- [PROFILING.md](docs/PROFILING.md): profiler captures and the CLI that reads them
- [MATERIALS.md](docs/MATERIALS.md): where material textures come from
- [STUDIO-PANELS.md](docs/STUDIO-PANELS.md): panels and pop-out windows
- [UI-PARITY.md](docs/UI-PARITY.md): how the UI was matched to Studio

## Not affiliated with Roblox

rustudio is an independent project. It is not made, endorsed or supported
by Roblox Corporation. "Roblox" and "Roblox Studio" are trademarks of Roblox
Corporation.

This repository doesn't redistribute Roblox Studio or its content. Studio's
built-in content is downloaded from Roblox's own CDN onto your machine on
first launch.

## License

Licensed under the [GNU General Public License v3.0](LICENSE) (`GPL-3.0-only`).
Forks and derivative works must remain under GPL-3.0, preserve copyright and
license notices, and clearly state any changes made. Vendored crates in
`vendor/` keep their own licences.
