# Security policy

## Supported versions

Only the [latest release](https://github.com/jonez-x/clipr/releases/latest) receives security fixes.

## Reporting a vulnerability

Please **don't open a public issue** for security problems. Report them privately through GitHub instead: go to the [Security tab](https://github.com/jonez-x/clipr/security), then **Report a vulnerability**.

Include what you found, how to reproduce it, and what an attacker could do with it. You'll get an answer within a week. Once a fix is released, you'll be credited in the release notes unless you'd rather stay anonymous.

## Known design decisions

- **League client API without certificate checks:** the League client serves its local API at `https://127.0.0.1:2999` with a self-signed certificate. Clipr skips certificate verification for that one address only and never sends data to it.
- **Update check:** once at startup and once a day, Clipr asks `api.github.com` for the latest release, with certificate checks and a `Clipr/<version>` user agent and nothing else. It can be turned off in the settings. When you click *Update*, Clipr downloads `clipr-setup.exe` from the release, refuses it unless its SHA-256 matches the published `.sha256` file, and only then runs it.
- **No network access otherwise:** no telemetry and no uploads.
- **Child processes:** Clipr starts `ffmpeg` and `ffprobe` from its own folder or from your `PATH`. Anyone who can write to those locations can already run code as you.
