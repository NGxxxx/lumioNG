# Building LumioNG

LumioNG is a pure-Rust Cargo workspace with a native [Slint](https://slint.dev) UI. The desktop binary is
`lumio-ng`, built from the crate `crates/lumio-app`. There is no Node.js / webview step any more.

## 1. Prerequisites

All platforms: [Rust](https://www.rust-lang.org/tools/install) **stable** (rustup, or `mise use -g rust@stable`).

### Linux (Debian / Ubuntu)

```sh
sudo apt install build-essential pkg-config libclang-dev libkrb5-dev libfontconfig-dev \
  libxkbcommon-dev libxcb-shape0-dev libxcb-xfixes0-dev
```

`libkrb5-dev` + `libclang-dev` are needed by Kerberos (GSSAPI) auth, which is always on for Linux and Windows
builds; fontconfig / xkbcommon / xcb by the Slint winit backend. Other distros: install the equivalent
`-devel` packages (Fedora: `clang-devel krb5-devel fontconfig-devel libxkbcommon-devel libxcb-devel`).

### Windows

Visual Studio 2022 Build Tools with the "Desktop development with C++" workload (MSVC linker and Windows SDK),
then Rust with the default `x86_64-pc-windows-msvc` toolchain. Kerberos uses the built-in SSPI.
*Not yet built on Windows by this project outside CI; if a build script asks for libclang, install LLVM and set
`LIBCLANG_PATH`.*

### macOS

Xcode Command Line Tools (`xcode-select --install`). macOS builds have no Kerberos support (see README).
For the universal build: `rustup target add aarch64-apple-darwin x86_64-apple-darwin`.

## 2. Build, run, test

```sh
cargo run -p lumio-app                                     # run the app (debug)
cargo build --release -p lumio-app                         # target/release/lumio-ng (≈ 30 MB, stripped)
cargo run -p lumio-editor --example editor_demo            # editor widget demo

cargo test --workspace                                     # all tests
cargo clippy --workspace --all-targets -- -D warnings      # lints (CI fails on warnings)
cargo test --offline --manifest-path crates/lumio-editor/host-check/Cargo.toml   # editor embedding check
```

Tests that need a real MongoDB are `#[ignore]`d; run them against a disposable server with
`LUMIO_TEST_MONGO_URI=mongodb://localhost:27017 cargo test -p lumio-core -- --ignored`.

On small machines limit parallelism (`CARGO_BUILD_JOBS=2`): the release profile uses LTO with one codegen unit.

## 3. Packaging (installers)

Packaging uses [cargo-packager](https://github.com/crabnebula-dev/cargo-packager) **0.11.8** with the config in
[`Packager.toml`](../Packager.toml) at the repo root (product name `LumioNG`, identifier `LumioNG`, icons from
`assets/icons`). cargo-packager does not compile the app: build first, then package.

```sh
cargo install cargo-packager --locked --version 0.11.8     # once

cargo build --release -p lumio-app
cargo packager --config Packager.toml --formats deb,appimage    # Linux   → target/packages/*.deb, *.AppImage
cargo packager --config Packager.toml --formats nsis,wix        # Windows → *-setup.exe (NSIS), *.msi (WiX 3)
cargo packager --config Packager.toml --formats app,dmg         # macOS   → LumioNG.app, *.dmg
```

- Always pass `--config Packager.toml`. Without it cargo-packager searches `**/packager.toml` recursively and also
  finds copies in `.claude/worktrees/*` or `target/`.
- The binary is read from `target/release/lumio-ng` (relative to the repo root). If you build with
  `CARGO_TARGET_DIR` pointing elsewhere, link it first: `ln -s "$CARGO_TARGET_DIR" target` (only when `target/`
  does not exist yet).
- The tools (linuxdeploy, NSIS, WiX) are downloaded by cargo-packager on first use into its cache; the AppImage
  build runs linuxdeploy with `--appimage-extract-and-run`, so FUSE is not needed.
- **RPM is not produced**: cargo-packager 0.11 has no RPM format (deb, AppImage, pacman, NSIS, WiX, app, dmg only).
  Fedora/openSUSE users take the AppImage.
- `version` in `Packager.toml` must equal `[workspace.package] version` in `Cargo.toml`;
  `scripts/check-version.sh [vX.Y.Z]` checks both (and a tag). CI runs it.
- macOS universal build (what the release workflow does):

  ```sh
  cargo build --release -p lumio-app --target aarch64-apple-darwin
  cargo build --release -p lumio-app --target x86_64-apple-darwin
  mkdir -p target/release && lipo -create -output target/release/lumio-ng \
    target/aarch64-apple-darwin/release/lumio-ng target/x86_64-apple-darwin/release/lumio-ng
  codesign --force -s - target/release/lumio-ng
  cargo packager --config Packager.toml --formats app,dmg --target universal-apple-darwin
  ```

Inspect a Linux package without installing it:

```sh
dpkg-deb -I target/packages/lumio-ng_*_amd64.deb      # control: Package, Depends
dpkg-deb -c target/packages/lumio-ng_*_amd64.deb      # files: usr/bin/lumio-ng, .desktop, hicolor icons
( mkdir -p /tmp/ai && cd /tmp/ai && /path/to/lumio-ng_*_x86_64.AppImage --appimage-extract )
```

### Releases

`.github/workflows/release.yml` runs on a pushed `vX.Y.Z` tag: it checks the tag against the versions, builds on
Linux (Ubuntu 22.04, for an older glibc), Windows and macOS (universal), packages, adds portable zips (Windows exe,
macOS `.app`) and uploads everything to a **draft** release with the notes from `.github/release-notes.md`.
Review and publish the draft by hand. `.github/workflows/ci.yml` runs tests, clippy and the host-check on pushes
to `main` and on pull requests.

Optional signing secrets (each step is skipped when its secrets are missing):

| Secret | Used for |
|---|---|
| `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD` | base64 `.p12` Developer ID certificate + password, imported into a temporary keychain |
| `APPLE_SIGNING_IDENTITY` | e.g. `Developer ID Application: Name (TEAMID)`; written into `Packager.toml` `[macos]` at build time |
| `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` | notarization of the `.app` (app-specific password) |
| `WINDOWS_CERTIFICATE`, `WINDOWS_CERTIFICATE_PASSWORD` | base64 `.pfx` code-signing certificate + password; its thumbprint is written into `Packager.toml` `[windows]` |

Without them macOS builds are ad-hoc signed (users clear the quarantine flag, see release notes) and Windows
installers are unsigned (SmartScreen warning).

## 4. Client-side field level encryption (`csfle`)

CSFLE is opt-in: it links the native [libmongocrypt](https://github.com/mongodb/libmongocrypt), which must be
installed at build time and shipped with the app. The official release builds do not include it.

1. Build and install libmongocrypt and point `MONGOCRYPT_LIB_DIR` at it:

   ```sh
   git clone --branch 1.18.2 https://github.com/mongodb/libmongocrypt.git
   cmake -S libmongocrypt -B libmongocrypt/build -DCMAKE_BUILD_TYPE=Release -DENABLE_ONLINE_TESTS=OFF \
     -DBUILD_TESTING=OFF -DCMAKE_INSTALL_PREFIX=/usr/local
   cmake --build libmongocrypt/build --target install && sudo ldconfig
   export MONGOCRYPT_LIB_DIR=/usr/local/lib
   ```

2. Build the app with the feature. The feature lives on `lumio-core`; Cargo passes it through from the
   workspace root:

   ```sh
   cargo build --release -p lumio-app --features lumio-core/csfle
   ```

   To get a shorter `--features csfle`, add this one line to `crates/lumio-app/Cargo.toml` (not done yet):

   ```toml
   [features]
   csfle = ["lumio-core/csfle"]
   ```

3. Ship the library: the binary then needs `libmongocrypt.so.0` and `libkms_message.so.0` (`mongocrypt.dll` on
   Windows) at run time. The AppImage should pick them up automatically (linuxdeploy copies linked libraries; not yet
   verified with a csfle build). For the
   `.deb`, either add the distro package to `[deb] depends` in `Packager.toml` (Debian/Ubuntu: `libmongocrypt0`,
   check its version is compatible) or copy the files with `[deb] files`. Windows/macOS: not verified.

## 5. Third-party notices

`NOTICE` lists every crate linked into `lumio-ng` on any platform with its license. Regenerate it after
dependency changes with `scripts/gen-notice.sh` (needs only cargo). Licensing rules, including Slint under
GPL-3.0-only, are in [`LICENSING.md`](../LICENSING.md).
