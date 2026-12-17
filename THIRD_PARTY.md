# Third-party software in WinDive for Windows x64

WinDive adapts the Windows client, launcher, installer and Live runtime from
[Freefall](https://github.com/walidboulanouar/freefall). Copyright (c) 2026
Freefall contributors. Keep the [MIT license](LICENSE) with the source and
the matching `LICENSE.txt` in the installation. The MIT grant for Freefall
does not set the terms of every library shipped with it.

## WinDive 1.0.7 speech components

The portable Rust executable includes the [GigaAM v4 streaming graph layout](clients/windows/src/windive/giga/LAYOUT.md)
derived from [GigaAM](https://github.com/salute-developers/GigaAM) by Giga.
See the [GigaAM MIT license](clients/windows/src/windive/giga/GigaAM-LICENSE).
WinDive downloads the checkpoint from Giga and the native CPU runtime from
[Microsoft's ONNX Runtime distribution on PyPI](https://pypi.org/project/onnxruntime/1.23.2/)
only when requested. The local speech folder retains the GigaAM license
and ONNX Runtime's LICENSE, ThirdPartyNotices.txt and Privacy.md.
When explicitly selected, the optional [Type](https://gigatype.app/) integration
reads a compatible GigaAM ASR graph and ONNX Runtime from an existing local
installation. The executable contains no Type model, vocabulary, runtime or
application files. Those components remain subject to their original terms.

The older MSI build instructions below only apply to the legacy desktop client.

## Rebuild the notice bundle

Run the following from the repository root after preparing the Windows
staging directory and before invoking WiX. Use the same Cargo workspace,
target and Rust toolchain that built the executable. Use a trusted staging
directory because the check runs its isolated Python to query Pillow.

```powershell
& ./clients/windows/packaging/third-party-notices.ps1 -Stage ./clients/windows/packaging/out/stage -HostPython python
```

The collector needs Python 3.11 or later, the local Cargo cache, the Rust
standard library copyright document and license files from the matching
`rust-docs` installation, and Git for Windows. Use `-RuntimeLicenses` to point
to the matching `share/licenses` directory if Git lives elsewhere. Files
from Git supply checksum-pinned **reference texts** only. No Git DLLs are
added. Cargo runs locked and offline. To inspect a staged build without
writing to it, pass a separate directory to `-OutputDirectory`.

The collector creates three files which should accompany binary releases.

* `THIRD_PARTY_NOTICES.txt` contains package versions, attribution and license
  texts grouped by exact content. Every source of a shared text is listed.
* `licenses/index.json` records notice hashes, the selected Cargo crates,
  Python distributions, paths and hashes for supplied component inventories
  (SBOMs), Pillow features, and Vosk model and runtime fingerprints.
* `licenses/rust-COPYRIGHT-library.html` reproduces the Rust standard
  library notices supplied by the toolchain.

## Inventory checked on 17 December 2026

| Component | Evidence and distribution notes |
| --- | --- |
| Windows client | 44 third-party Cargo packages in the normal and build graph for `freefall-windows` on `x86_64-pc-windows-msvc`. All offer MIT terms. Preserve the additional Unicode 3.0 terms of `unicode-ident`. Package checksums come from `clients/Cargo.lock`. |
| Embedded CPython 3.13.17 | Keep `brain/python/LICENSE.txt` with the original runtime. The installer adds the application, its packages and Python import configuration. |
| 36 installed Python distributions including Freefall | License files were present in all 36 metadata directories. Preserve the original notices, including those for Pillow and pywin32. Certifi ships the MPL-covered certificate bundle and its Python sources in `brain/python/Lib/site-packages/certifi`. |
| Pillow 13.0.0 | Its generic SBOM lists optional libimagequant and FriBiDi. Both features were unavailable in the Windows wheel tested. Recheck each new wheel and its linked libraries. |
| Native wheel inventories | Five bundled CycloneDX files cover parts of cryptography, Pillow, pydantic-core and rpds-py. Their individual component entries can include build-only and optional dependencies. |
| Vosk and Russian model | The [staging script](clients/windows/packaging/stage-speech.ps1) pins Vosk API 0.3.45 and `vosk-model-small-ru-0.22`. Keep `speech/LICENSE.txt`, `speech/NOTICE.txt` and the model README. The notice collector checks the extracted binaries and model separately. |
| MinGW runtimes in the Vosk wheel | The wheel ships `libgcc_s_seh-1.dll`, `libstdc++-6.dll` and `libwinpthread-1.dll` without separate license files. The collector includes GPLv3, GCC Runtime Library Exception 3.1 and MinGW-w64 winpthreads reference texts. |

## Remaining binary release checks

* Establish the exact build provenance and applicable redistribution terms
  of the three MinGW DLLs. Verify exception eligibility and whether source
  distribution or another fulfillment step applies to the DLLs themselves.
  The reference texts alone do not establish this.
* Reconcile embedded native libraries in Vosk, Python wheels and the
  Microsoft runtime with their upstream release notices and source records.
  Cargo inventories cover the Windows Rust project only. Wheel metadata
  alone cannot establish all statically linked dependencies.
* Recheck the license and notices of newly imported Freefall code, including
  any separately licensed assets. Compare the installed files with the notice
  bundle built from the same release tree. Preserve each original license.
