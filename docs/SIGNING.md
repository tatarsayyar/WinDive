# Code signing policy

WinDive is a Windows desktop application maintained at [tatarsayyar/WinDive](https://github.com/tatarsayyar/WinDive). Read the [privacy policy](PRIVACY.md) and [component licenses](THIRD_PARTY.md).

## Current status

The standalone updater checks a signed manifest. Check Authenticode separately with `Get-AuthenticodeSignature .\WinDive.exe`. The 6.4.0 executable reports `NotSigned`. Its SHA-256 can be checked against the published checksums. An update signature protects the WinDive updater. Windows verifies publisher signatures separately.

WinDive has prepared a workflow for [SignPath.io](https://signpath.io/) and [SignPath Foundation](https://signpath.org/). Approval has not been obtained. No Foundation certificate or Microsoft Store listing is claimed. If the project is accepted, the Foundation will be the certificate holder. Use the Windows file properties to verify each download. Do not disable Windows security checks.

## Responsibilities and process

- Authors and reviewers are the [repository owner](https://github.com/tatarsayyar) and maintainers entrusted with write access by the owner. Maintainers review external contributions before merging.
- The [repository owner](https://github.com/tatarsayyar) is the designated signing approver. Each Foundation signing request requires manual review and approval. All contributors with signing access must use MFA for GitHub and SignPath.
- The [signing workflow](../.github/workflows/signpath.yml) builds the Windows executable from the reviewed main branch with locked dependencies. The approval covers one WinDive.exe file. Third-party installers, speech packs and other downloaded binaries are excluded.
- Before publication, check the Authenticode signature, timestamp, version and build origin. Generate the update manifest and SHA-256 checksums from the final signed bytes. Never replace an already published executable in place.
- Report suspected abuse through the [security contact](../.github/SECURITY.md). Do not post credentials or personal data.

## Подпись программы

В выпуске 2.0.2 подписан манифест обновления. Сам EXE не имеет подписи издателя Windows. Интеграция с SignPath подготовлена. Одобрения фонда и публикации в Microsoft Store пока нет. Владелец репозитория проверяет и подтверждает каждый запрос подписи. Голосовые пакеты и сторонние программы в запрос не входят. [Политика конфиденциальности](PRIVACY.md).
