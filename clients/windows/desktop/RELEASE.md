# WinDive release process

The source baseline is Freefall 9f629e494186bab87a19731037c3d03981a15d91. The Windows port selectively incorporates changes reviewed through 8fc22dd0255aebf05d1aa777dd2920ebdcdd472a, including static CRT linkage, MSI and PE import checks, keyboard-layout preservation and scroll units. WinDive retains its own desktop session, audio handoff, first-use notice and signed update feed. Other upstream changes have not been merged wholesale.

A weekly read-only GitHub workflow compares the Freefall main revision with freefall-reviewed.txt. For each change, inspect the compare link and licenses, port compatible fixes and their tests, update the reviewed revision, then run Windows CI. No upstream executable or release manifest is trusted by the WinDive updater.

## Build

Use Windows x64, Visual Studio Build Tools with C++ and Windows SDK, Rust MSVC with rust-docs, Python 3.13, PowerShell 7, Git for Windows and .NET SDK. These are build dependencies only. From the project root run

```powershell
$env:WINDIVE_RELEASE_REPOSITORY = 'tatarsayyar/WinDive'
./clients/windows/packaging/build-msi.ps1 -Version 0.7.1
./clients/windows/desktop/soak-handoff.ps1 -Seconds 300
```

Run check-msi.ps1 -Msi <absolute MSI path> on disposable clean hosts only. It installs, checks and uninstalls. On Windows 10 and 11 x64 test the Start menu as a standard user, a device change, an RDP reconnect and a dictation pause. Confirm the foreground window after a spoken switch, with the assistant listening before and after dictation. Record misses as well as successful latency. GitHub-hosted Windows Server runners do not cover client Windows or a live microphone.

## Distribution

Use the publisher's trusted Windows code-signing certificate and timestamping on the desktop and native executables before WiX, and on the final MSI before generating the manifest. Without a certificate disclose the unsigned status. The separate update-signing private key is stored under DPAPI on the publishing machine. Never commit private keys, profile settings or captures.

```powershell
./clients/windows/desktop/sign-feed.ps1 -Version 0.7.1
./clients/windows/desktop/check-feed.ps1 -Version 0.7.1
```

Publish WinDive-0.7.1-x64.msi and WinDive-Windows.json together. Check both assets after download. A rebuild has a new digest and needs a new version after publication. Retain the previous package for manual rollback. Do not point clients at the upstream release feed.
