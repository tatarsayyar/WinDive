# WinDive privacy and security

WinDive can read screen contents and perform actions as the signed-in Windows user. Keep confidential windows closed when testing. The global stop shortcut is Ctrl + Shift + Space or the alternate key shown in the app.

* TinyASR runs on the PC after the initial download. Google speech (also in hybrid mode) transmits audio. Google TTS transmits reply text.
* AI tasks can send instructions, UI labels and screenshots to the configured provider. Live WS also sends microphone audio. External clients may keep their own history.
* WinDive uses Windows DPAPI for saved connection profiles. Never share profiles, credentials or unredacted logs in an issue.
* WinDive validates the signed update manifest and verifies the executable against it before replacement. The EXE is not Authenticode-signed. For manual downloads, compare the SHA-256 checksum on the official release page. Do not bypass Windows security controls.

For a suspected vulnerability, contact the maintainer privately. Do not post exploit details or personal data in a public issue.
