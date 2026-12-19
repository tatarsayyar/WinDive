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

## Freefall

[The upstream review](workflows/upstream.yml) checks the pinned revision daily. Review compatible patches manually, run the tests and advance the pin only after review. The scheduled job records a summary. Use the manual workflow to request a temporary patch archive.
