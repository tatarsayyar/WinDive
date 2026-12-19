# Building WinDive

The **main** branch contains the current Windows app. Each public release points to a version tag. See the [release history](https://github.com/tatarsayyar/WinDive/releases) for previous builds and their source.

## Windows x64

Install the stable Rust MSVC toolchain, Visual Studio Build Tools with C++ and the Windows SDK. From the repository root in PowerShell run

```powershell
cargo test --locked --manifest-path clients/Cargo.toml -p freefall-windows
./clients/windows/packaging/build-portable.ps1
```

The script builds a static-CRT release under `clients/windows/packaging/out/` and runs the offline self-test. [WinDive source](../clients/windows/src/windive/) contains the desktop UI, local speech integration, overlay, planner and updater. The [archived source tree](https://github.com/tatarsayyar/WinDive/tree/v1.0.14) preserves retired clients, packaging tools and benchmarks. Keep these out of the current app tree.

## Release checklist

1. Check the version resources. Run the Windows tests and the [interactive acceptance scenario](../clients/windows/WINDIVE-ACCEPTANCE.ru.md) on an isolated profile.
2. Maintainers build with `-SignFeed` on the signing workstation. Calculate the SHA-256 of the final EXE, verify the manifest with the current and previous release, and keep signing material outside the repository.
3. Publish the three files WinDive.exe, WinDive-Rust.json and SHA256SUMS.txt as release assets at the tested commit on main. Never commit binaries or model weights. Use the release notes for the changelog. The release workflow independently verifies the published files.
4. Test an update from the previous release, restart and check the rollback file. Remove scratch profiles, old test packages and disposable artifacts. Keep user profiles and working copies intact.

## Refresh product screenshots

After a version bump or a change to the Windows UI, run these commands from the repository root in PowerShell 7.3 or later on Windows.

```powershell
./clients/windows/packaging/gallery.ps1
./clients/windows/packaging/gallery.ps1 -Check
```

The ignored Rust test renders the actual native controls and paint code at 200% in a hidden window with an empty profile. It never captures the screen or starts a voice session. Review all six PNGs in `docs/screens` at full size and commit them together with `gallery.txt`. The Windows build checks their hashes, the UI source fingerprint and the app version. Never use a live account in screenshots.

Both READMEs, the user guides and the site use stable image paths. Publish the same reviewed static files to the official site and confirm they match GitHub Pages. Check the [Skydive availability statement](https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac) before each release and revise both comparisons if support changes.

## Freefall

[The upstream review](workflows/upstream.yml) checks the pinned revision daily. Review compatible patches manually, run the tests and advance the pin only after review. The scheduled job records a summary. Use the manual workflow to request a temporary patch archive.
