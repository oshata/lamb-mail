# Lamb Mail

[![AppImage CI](https://github.com/oshata/lamb-mail/actions/workflows/appimage.yml/badge.svg?branch=main)](https://github.com/oshata/lamb-mail/actions/workflows/appimage.yml)

**A fast, local-first email, calendar, and contacts app for Linux, distributed as a single AppImage.**

Lamb Mail stores your mail, schedules, and contacts locally on your machine, works offline by default, and includes optional AI assistance and user-approved automations without locking you into any cloud provider.

## Downloads

| Architecture | Download | Notes |
| --- | --- | --- |
| **Linux x86_64 (Intel / AMD PCs — most users)** | [Lamb-Mail-0.2.4-x86_64.AppImage](https://github.com/oshata/lamb-mail/releases/download/v0.2.4/Lamb-Mail-0.2.4-x86_64.AppImage) | Recommended for standard 64-bit PCs & laptops |
| **Linux aarch64 (ARM64)** | [Lamb-Mail-0.2.4-aarch64.AppImage](https://github.com/oshata/lamb-mail/releases/download/v0.2.4/Lamb-Mail-0.2.4-aarch64.AppImage) | For ARM64 Linux boards & VMs |
| All Releases & Checksums | [GitHub Releases](https://github.com/oshata/lamb-mail/releases/latest) | Includes `.zsync` delta files, `SHA256SUMS`, plus Arch `packaging/PKGBUILD` & Flatpak manifest |

## Screenshots

| Mail (Dark · Cal Sunset) | Mail (Light · Cal Sunset) |
| :---: | :---: |
| ![Lamb Mail Dark Mode](docs/screenshots/mail-dark.png) | ![Lamb Mail Light Mode](docs/screenshots/mail-light.png) |

| Calendar | Contacts | Settings |
| :---: | :---: | :---: |
| ![Lamb Mail Calendar](docs/screenshots/calendar-dark.png) | ![Lamb Mail Contacts](docs/screenshots/contacts-dark.png) | ![Lamb Mail Settings](docs/screenshots/settings-dark.png) |

## Features

- **Email:**
  - Fast three-pane layout with full keyboard navigation.
  - IMAP and SMTP support, including Gmail and Microsoft OAuth sign-in.
  - Offline queueing with automatic retries when you reconnect.
  - Rich-text compose with file attachments, auto-saved drafts, signatures, and Undo Send.
  - Customizable mail rules and built-in junk filtering.
- **Calendar & Contacts:**
  - Day, week, month, and year calendar views with recurring-event and time zone support.
  - CalDAV and CardDAV sync, meeting invite RSVPs, and quick natural-language event creation.
  - Local address book with vCard import/export and smart recipient autocomplete.
- **Privacy & Security by Default:**
  - Local-first storage with full-text search across your messages and attachments.
  - Encrypted TLS connections and OS keyring credential storage.
  - Sanitized HTML email rendering inside an isolated viewer.
  - Strict network controls, including a local-only mode that blocks all external connections.
- **Optional AI & Automations:**
  - Turned off by default—bring your own local model server or connect an API provider (such as Anthropic or OpenAI-compatible endpoints) with monthly spending limits.
  - Summarize threads, draft replies, extract action items, and run hybrid keyword + semantic search.
  - Built-in Model Context Protocol (MCP) support and bounded automations that require explicit approval for sensitive actions, support dry runs and undo, and record every action in an audit log.
- **Migration, Accessibility & Languages:**
  - Import existing mail and contacts from Apple Mail, Thunderbird profiles, and vCard files.
  - Screen-reader and keyboard accessibility support.
  - Available in English, Spanish, French, and Arabic (with full right-to-left layout support).

## Running the AppImage

Pre-built AppImages are tested automatically across Ubuntu (22.04, 24.04), Debian (12, 13), Fedora (41, 42), Arch Linux, openSUSE Tumbleweed, and Linux Mint 22 for both `x86_64` and `aarch64`.

After downloading a `Lamb-Mail-*.AppImage` release:

```bash
chmod +x Lamb-Mail-*.AppImage
./Lamb-Mail-*.AppImage
```

To cleanly remove desktop integration entries created by the AppImage:

```bash
./Lamb-Mail-*.AppImage --uninstall
```

## Building from Source & Development

No host Rust or Node.js installation is required—the build and test scripts run inside a pinned Docker container:

```bash
# Build the release AppImage into dist/
bash packaging/build.sh

# Run the full workspace test suite
bash packaging/cargo-in-container.sh test --workspace --locked

# Launch-test the AppImage across supported Linux distributions
bash packaging/test-matrix.sh
```

## Documentation & Security

- Architecture specifications and design records live in [`docs/`](docs/).
- Security architecture, threat model, and reporting instructions are in [`SECURITY.md`](SECURITY.md).
- Release legal review notes are in [`docs/legal-review-1.0.md`](docs/legal-review-1.0.md).

## License

Lamb Mail is licensed under the **Apache License, Version 2.0** (`Apache-2.0`). See [`LICENSE`](LICENSE) and [`docs/adr/0009-license-apache-2.md`](docs/adr/0009-license-apache-2.md).
