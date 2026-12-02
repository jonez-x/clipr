# Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

> **Status:** applied for. Until the SignPath Foundation approves the project, releases are unsigned and Windows SmartScreen may warn on download.

## What gets signed

Every published release signs two files:

- `clipr.exe`, the app itself, also inside the portable zip
- `clipr-setup.exe`, the installer

The bundled `ffmpeg.exe` and `ffprobe.exe` are built from the official FFmpeg source by [`scripts/build-ffmpeg.sh`](../scripts/build-ffmpeg.sh) in the same workflow, but are not signed.

## How signing works

Signing happens only in the [release workflow](../.github/workflows/release.yml) on GitHub-hosted runners, never on a personal machine:

1. A version tag (`v*`) starts the workflow.
2. The workflow builds `clipr.exe` from the tagged commit and sends it to SignPath.
3. An approver reviews and releases the signing request in SignPath. The signed file comes back and goes into the zip and the installer.
4. The installer is signed the same way and published together with SHA-256 checksums.

Builds from forks or pull requests are never signed. Every signed file carries the product name *Clipr* and the version of its release.

## Team roles

| Role | Members |
|---|---|
| Committers and reviewers | [members of the repository](https://github.com/jonez-x/clipr/graphs/contributors) with write access: [jonez-x](https://github.com/jonez-x) |
| Approvers | [owner of the repository](https://github.com/jonez-x): [jonez-x](https://github.com/jonez-x) |

- **Committers** may push to the repository.
- **Reviewers** review every change from outside contributors before it is merged.
- **Approvers** approve each signing request in SignPath.

All team members use multi-factor authentication on GitHub and SignPath.

## Privacy

See the [privacy policy](../PRIVACY.md). In short: Clipr sends no data anywhere, except an optional update check against GitHub, which can be turned off in the settings. The installer shows this notice before installing.
