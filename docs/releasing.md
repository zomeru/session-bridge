# Packaging and releases

`@zomeru/session-bridge` uses the Cargo package name `zomeru-session-bridge` and installs the `session-bridge` executable.

## Install a release binary

Download the archive for the current operating system and architecture and the release's `SHA256SUMS`. Use the installer from the same tagged source checkout, or verify the archive checksum before extracting and running its bundled installer. The installers verify the checksum and run the new binary's `--version` before placing it in the destination.

| System | Archive suffix |
| --- | --- |
| Windows 11 x64 | `x86_64-pc-windows-msvc.zip` |
| Windows 11 ARM64 | `aarch64-pc-windows-msvc.zip` |
| Linux or WSL x64 | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux or WSL ARM64 | `aarch64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon | `aarch64-apple-darwin.tar.gz` |

On Linux or WSL, from the checkout:

```sh
./scripts/install.sh /path/to/session-bridge-v0.1.0-x86_64-unknown-linux-gnu.tar.gz /path/to/SHA256SUMS
export PATH="$HOME/.local/bin:$PATH"
session-bridge --version
```

On an Apple Silicon Mac:

```sh
./scripts/install.sh /path/to/session-bridge-v0.1.0-aarch64-apple-darwin.tar.gz /path/to/SHA256SUMS
export PATH="$HOME/.local/bin:$PATH"
session-bridge --version
```

On Windows x64, in PowerShell:

```powershell
.\scripts\install.ps1 -Archive C:\path\to\session-bridge-v0.1.0-x86_64-pc-windows-msvc.zip -Checksums C:\path\to\SHA256SUMS
$env:Path = "$env:LOCALAPPDATA\Programs\SessionBridge;$env:Path"
session-bridge --version
```

Add the same directory to your shell startup file or Windows user PATH to keep it across terminals. For Windows and WSL together, install each platform's binary in its own environment. From PowerShell, open the intended distro with `wsl.exe --distribution NAME` and use the Linux instructions inside it.

For an upgrade, repeat the checksum-verified install with `--replace` on Unix or `-Replace` on Windows. Close any running copy before upgrading. To uninstall, run `./scripts/install.sh --uninstall` or `.\scripts\install.ps1 -Uninstall`. Supply the same `--bin-dir` or `-BinDir` used for a custom installation. Configuration and session data can be managed separately.

The prebuilt binaries bundle SQLite and zstd. GNU/Linux packages are built on Ubuntu 22.04, with glibc 2.35. Linux distributions with older glibc versions need a build on a compatible system. macOS artifacts are built for Apple Silicon with deployment target macOS 11.0. Hosted smoke tests exercise the macOS runner's OS version. Windows artifacts use the static MSVC runtime. The checksums check integrity against the release's manifest. OS signing and macOS notarization are pending, so Gatekeeper or SmartScreen may prompt about the source of the executable.

## Build and verify locally

Install the pinned Rust toolchain using rustup. The bundled SQLite and zstd builds need the native C compiler and linker. On Windows use Visual Studio Build Tools with the C++ workload for the target architecture. On macOS use the Xcode command-line tools.

```sh
cargo test --locked --workspace --all-targets
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo build --release --locked --target x86_64-unknown-linux-gnu
pwsh -File scripts/package.ps1 -Target x86_64-unknown-linux-gnu
./scripts/smoke-install.sh dist/session-bridge-v0.1.0-x86_64-unknown-linux-gnu.tar.gz dist/session-bridge-v0.1.0-x86_64-unknown-linux-gnu.tar.gz.sha256
cargo package --locked
```

Substitute the host's target triple for a native Mac or Windows build. For macOS release builds, set `MACOSX_DEPLOYMENT_TARGET=11.0`. For Windows release builds, set `$env:RUSTFLAGS = '-C target-feature=+crt-static'` and run `.\scripts\smoke-install.ps1 -Archive PATH -Checksums PATH.sha256` against the ZIP. Every smoke test uses a temporary install directory.

Install from the repository with `cargo install --path . --locked`, then remove that installation with `cargo uninstall zomeru-session-bridge`. After an authorized crates.io publication, `cargo install zomeru-session-bridge --locked` installs the same `session-bridge` command. The native shell installers and Cargo checkout are the current distribution paths. A Homebrew formula or WinGet manifest can use the verified archives after publication and approval for the respective registry.

For optional fast local formatting feedback, run `git config core.hooksPath scripts/git-hooks` before committing.

## Prepare or publish a release

1. Update the semantic version in `Cargo.toml` and `Cargo.lock`. Move the release's highlights from Unreleased into the matching changelog section.
2. Run the normal CI checks. Dispatch the **Release candidate** workflow with its default input to build the five native assets, collect third-party notices, exercise installers, and generate `SHA256SUMS`.
3. Inspect the `release-candidate` artifact and verify the mandatory desktop acceptance checks on disposable sessions. Hosted runners test the CLI and installers. Desktop integration, workspace association and actual resumption require the corresponding applications on Windows with WSL2 and on Apple Silicon. See the [compatibility matrix](../implementation_plans/rust-rewrite/compatibility-matrix.md).
4. Once approval is recorded, create and push the matching `vX.Y.Z` tag, then dispatch the workflow on that tag with `create_draft=true`. The draft job verifies the tag and checksums again, generates GitHub notes, and attaches the verified archives to an unpublished draft. Use required reviewers on the `release` environment when available. Review the draft and publish it separately after approval.
5. After independent approval for crates.io, run `cargo publish --locked --dry-run` and then `cargo publish --locked` from the approved checkout. Treat Homebrew and WinGet publication as separate release steps.

The workflow matrix uses standard hosted runners. The macOS runner and both ARM runners are selected explicitly. The job verifies the native Rust host triple before compiling. [GitHub-hosted runners](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)
