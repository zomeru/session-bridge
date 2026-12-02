# Install and package a release

Pick the archive for the machine where you'll run Session Bridge. If you work on Windows and WSL, install a separate binary in each environment.

| System | Archive suffix |
| --- | --- |
| Windows 11 x64 | `x86_64-pc-windows-msvc.zip` |
| Windows 11 ARM64 | `aarch64-pc-windows-msvc.zip` |
| Linux or WSL x64 | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux or WSL ARM64 | `aarch64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon | `aarch64-apple-darwin.tar.gz` |

## Install, upgrade, or uninstall

Download your archive and the matching `SHA256SUMS`. Use the installer from the tagged checkout. If you use the installer bundled in the archive, verify the archive checksum before extracting it. The installer also checks the checksum and runs `--version` before copying the binary.

On Linux, WSL, or macOS, replace the filenames below with your downloaded files.

```sh
./scripts/install.sh /path/to/your_archive.tar.gz /path/to/SHA256SUMS
export PATH="$HOME/.local/bin:$PATH"
session-bridge --version
```

In Windows PowerShell, use the ZIP and its checksum manifest.

```powershell
.\scripts\install.ps1 -Archive C:\path\to\your_archive.zip -Checksums C:\path\to\SHA256SUMS
$env:Path = "$env:LOCALAPPDATA\Programs\SessionBridge;$env:Path"
session-bridge --version
```

Add the install directory to your shell startup file or Windows user `PATH` to use it in new terminals. Close any running copy before upgrading. Repeat the install with `--replace` on Unix or `-Replace` on Windows. To remove the binary, run `./scripts/install.sh --uninstall` or `.\scripts\install.ps1 -Uninstall`. If you installed to a custom directory, pass that same `--bin-dir` or `-BinDir` when you uninstall. Your sessions and bridge data stay in their stores.

The Linux packages use glibc 2.35 from the Ubuntu 22.04 build image. Build on your own system if it has an older glibc. The Apple Silicon build targets macOS 11.0, and the Windows build statically links the MSVC runtime. Signing and macOS notarization are pending, so your OS might ask you to verify the binary's source.

## Build and check an archive locally

Install the pinned Rust toolchain and a native C toolchain to build SQLite and Zstandard. On Windows, use the Visual Studio Build Tools C++ workload for your architecture. On macOS, use the Xcode command-line tools.

Run this example for Linux x64. The smoke test installs into a temporary directory.

```sh
target=x86_64-unknown-linux-gnu
cargo build --release --locked --target "$target"
pwsh -File scripts/package.ps1 -Target "$target"
archive="dist/session-bridge-v0.1.0-$target.tar.gz"
./scripts/smoke-install.sh "$archive" "$archive.sha256"
cargo package --locked
```

Substitute your target triple and release version when needed. Set `MACOSX_DEPLOYMENT_TARGET=11.0` for a macOS release build. For Windows, set `$env:RUSTFLAGS = '-C target-feature=+crt-static'` before building, then run `.\scripts\smoke-install.ps1 -Archive your_archive.zip -Checksums your_archive.zip.sha256`.

You can also install from the checkout with `cargo install --path . --locked` and remove it with `cargo uninstall zomeru-session-bridge`.

## Prepare a release

1. Update the version in `Cargo.toml` and `Cargo.lock`. Move the relevant notes from Unreleased into the new version in `CHANGELOG.md`.
2. Run CI, then dispatch **Release candidate** with its defaults. The workflow builds and smoke-tests five native packages, collects license notices, and generates `SHA256SUMS`.
3. Review the `release-candidate` artifact and check the [Desktop workflows](compatibility.md) with disposable sessions. Hosted runners cover the command-line build and installers.
4. After approval, create and push the matching version tag. Dispatch the workflow on that tag with `create_draft=true`, then review the draft and attached archives before publishing.
5. For a separate crates.io release, get approval and run `cargo publish --locked --dry-run` before publishing. After publication, users can install with `cargo install zomeru-session-bridge --locked`. Homebrew and WinGet have their own release steps.
