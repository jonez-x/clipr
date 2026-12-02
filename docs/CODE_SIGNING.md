# Code signing policy

> **Status:** applied for. Until the SignPath Foundation approves the project, releases are unsigned and Windows SmartScreen may warn on download.

Once approved: free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org).

## What gets signed

Every published release signs two files:

- `clipr.exe`, the app itself, also inside the portable zip
- `clipr-setup.exe`, the installer

The bundled `ffmpeg.exe` and `ffprobe.exe` are built from source by [`scripts/build-ffmpeg.sh`](../scripts/build-ffmpeg.sh) in the same workflow, but are not signed.

## How signing works

Signing happens only in the [release workflow](../.github/workflows/release.yml) on GitHub Actions, never on a personal machine:

1. A version tag (`v*`) starts the workflow on GitHub-hosted runners.
2. The workflow builds `clipr.exe` from the tagged commit and sends it to SignPath.
3. After an approver releases the signing request in SignPath, the signed file comes back and goes into the zip and the installer.
4. The installer is signed the same way, then published together with SHA-256 checksums.

Builds from forks or pull requests are never signed.

## Team roles

| Role | Who |
|---|---|
| Committers and reviewers | [jonez-x](https://github.com/jonez-x) |
| Approvers (release a signing request) | [jonez-x](https://github.com/jonez-x) |

Changes from outside contributors are merged only after review by a committer.

## Privacy

Clipr doesn't send data to other networked systems, with one exception: once at startup and once a day, it asks the GitHub API (`api.github.com`) whether a newer release exists. The request carries no personal data beyond what any HTTPS request reveals (IP address, `Clipr/<version>` user agent). It can be turned off in the settings. Downloading an update happens only when you click *Update*. Clips, game logs and settings never leave your computer.
