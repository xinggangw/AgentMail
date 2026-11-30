# Release checklist

Use the **Package release candidates** workflow to generate test packages for Apple Silicon and Windows x64. The workflow runs the Rust tests, builds the desktop installer and matching CLI, and archives them with SHA-256 checksums. Its artifacts are intended for release testing. The macOS CI build is ad-hoc signed, and the Windows CI installer is unsigned.

Before publishing a public release:

1. Confirm the repository is publicly reachable, turn on private vulnerability reporting, and review repository history for material that should stay private. Screenshots in the current tree use synthetic fixtures.
2. Keep the desktop version, Tauri bundle version, npm metadata and CLI version aligned. Run the complete test suite on the release candidate. Test install, login, sync and draft approval on a dedicated test account on macOS and Windows.
3. Produce the public macOS DMG with a Developer ID certificate and notarization. Produce the Windows installer with the project's Authenticode signing configuration. See the [Tauri signing guide](https://v2.tauri.app/distribute/sign/).
4. Recalculate the checksums after signing, then attach the signed packages, CLI executables and checksum files to a GitHub draft release. Review the public downloads and release notes before publishing.

## Repository history

Publish from a reviewed source snapshot with independent Git history. Keep development mailboxes, historical screenshots, diagnostics, local paths and signing credentials in the private development environment. Generate public screenshots with the synthetic UI fixtures.

## Signed distribution and in-app updates

Run the Windows candidate workflow first. In a fresh Windows VM, run `tools/uitest/windows-install-smoke.ps1` with the staged installer directory. Add `-RequireSignature` for a signed release to check Authenticode on both the installer and the installed app. For macOS use a Developer ID and notarization, then verify the signed app and stapled DMG. Keep test builds and signing keys in separate environments.

Embed the updater public key by setting `AGENTMAIL_UPDATE_PUBLIC_KEY` to the contents of the Tauri updater public-key file at build time. Provide `TAURI_SIGNING_PRIVATE_KEY` and its password from the signing environment. Build the signed release with `npm run tauri -- build --ci --config src-tauri/tauri.updater.conf.json --config /path/to/platform-signing.json`. On macOS, add `--bundles app,dmg` and use the second config to replace the default ad-hoc `bundle.macOS.signingIdentity` with your installed Developer ID Application identity. On Windows, add `--bundles nsis` and use the second config for your managed Authenticode signing configuration, for example `bundle.windows.signCommand`. Do not embed the updater private key in configuration, binaries, release files or logs.

Collect the Apple Silicon `.app.tar.gz`, Windows x64 `-setup.exe` and their matching `.sig` files. Generate `latest.json` with `node tools/update-manifest.mjs <mac-archive> <windows-installer> latest.json` and stage the files under the same versioned GitHub Release. Leave the public update feed disabled until the earlier public build has successfully installed a signed update on each OS. The updater rejects invalid signatures, missing signed versions and version mismatches. An optional build-time `AGENTMAIL_UPDATE_ENDPOINT` allows an HTTPS staging manifest.

[macOS signing and notarization](https://v2.tauri.app/distribute/sign/macos/) · [Windows signing](https://v2.tauri.app/distribute/sign/windows/) · [Tauri updater](https://v2.tauri.app/plugin/updater/)
