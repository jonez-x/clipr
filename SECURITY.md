# Security policy

## Supported versions

Only the [latest release](https://github.com/jonez-x/clipr/releases/latest) receives security fixes.

## Reporting a vulnerability

Please **don't open a public issue** for security problems. Report them privately through GitHub instead: go to the [Security tab](https://github.com/jonez-x/clipr/security), then **Report a vulnerability**.

Include what you found, how to reproduce it, and what an attacker could do with it. You'll get an answer within a week. Once a fix is released, you'll be credited in the release notes unless you'd rather stay anonymous.

## Known design decisions

- **League client API without certificate checks:** the League client serves its local API at `https://127.0.0.1:2999` with a self-signed certificate. Clipr skips certificate verification for that one address only and never sends data to it.
- **No network access otherwise:** Clipr makes no other network requests. It has no telemetry and no uploads.
- **Child processes:** Clipr starts `ffmpeg` and `ffprobe` from its own folder or from your `PATH`. Anyone who can write to those locations can already run code as you.
