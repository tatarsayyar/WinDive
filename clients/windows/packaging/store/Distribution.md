# WinDive Windows distribution

The existing GitHub channel and Microsoft Store channel have different owners for updates. Never upload a Store build as a portable update or the reverse.

## Microsoft Store

1. Use PowerShell 7.3+, the stable x64 MSVC Rust toolchain, Visual Studio Build Tools and the Windows SDK. From the repository root run:

```powershell
./clients/windows/packaging/build-store.ps1 -Preview
./clients/windows/packaging/gallery.ps1 -Store
```

2. Preview produces an unsigned local package, with a deliberately non-production identity. Do not submit it. The script compiles the Store feature, checks the channel and self-test, packs the x64 MSIX with MakeAppx, unpacks it and compares every input. The listing folder contains six local renders using an empty profile. See [listing and review notes](Submission.md).
3. After the publisher has verified eligibility, accepted the Microsoft agreements and reserved WinDive, copy the **three public strings** from [Product identity](https://learn.microsoft.com/en-us/windows/apps/publish/view-app-identity-details). Use the exact values, including the CN prefix. Then run:

```powershell
./clients/windows/packaging/build-store.ps1 -IdentityName $name -Publisher $publisher -PublisherDisplayName $displayName
```

4. Use the output under `packaging/out/Store-<version>/Submission/`. Test installation, voice, UI Automation, cancellation, tray, a second launch, upgrade and removal on an isolated Windows 11 PC. Run the Windows App Certification Kit on the installed test package. Never add a local test certificate to a production machine. Review [Store requirements](https://learn.microsoft.com/en-us/windows/apps/publish/store-readiness-checklist). A successful pack is not certification.
5. Use the MSIX submission flow. Confirm the rights to the name, privacy contact, contributor licenses, markets, IARC answers and review access. Never include keys in screenshots or packages. The Store signs approved MSIX packages.

## SignPath Foundation for the standalone EXE

1. Read the [Foundation terms](https://signpath.org/terms) and [GitHub integration requirements](https://docs.signpath.io/trusted-build-systems/github). Establish eligibility first. Disclose the adapted components described in [third-party notices](../../../../docs/THIRD_PARTY.md), current distribution, repository history and verifiable use. Confirm MFA and actual author, reviewer and approver roles. The owner must approve the terms and signing requests. Do not claim sponsorship until accepted.
2. If accepted, add the required Foundation acknowledgement to the public [Code signing policy](../../../../docs/SIGNING.md) and link the policy from release notes and download pages. Install the SignPath GitHub App only for this repository. Configure GitHub.com as trusted build system. Restrict signing to the reviewed workflow and main branch, require manual approval and load [the ZIP configuration](../signpath.xml). Confirm the PE version format with the Foundation.
3. Protect the GitHub environment `signpath` and restrict it to main. Use the environment secret `SIGNPATH_API_TOKEN` with submitter-only privileges and variables `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG`, `SIGNPATH_POLICY_SLUG`, `SIGNPATH_ARTIFACT_SLUG`. The repository variable `SIGNPATH_ENABLED` must remain unset until approval and configuration are complete. The default workflow dispatch builds without requesting a signature.
4. Run [WinDive Authenticode request](../../../../.github/workflows/signpath.yml) from reviewed main. Opt in to signing only for a new release. Approve in SignPath after reviewing provenance and the exact version. Verify the timestamp, signer and hash of the returned artifact. Never hand the updater private key to SignPath or GitHub.
5. On the signing workstation, use the signed WinDive.exe as the final binary. Run `sign-portable.ps1 -OutputDirectory <signed-folder>` and regenerate SHA256SUMS.txt including the signed models manifests. Verify with the previous stable client before publication. Rebuilding the executable at this point would invalidate the publisher signature. No workflow here publishes a release.
