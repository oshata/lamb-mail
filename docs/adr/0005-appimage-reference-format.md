# ADR-0005 — AppImage as the reference distribution format

**Status:** accepted · **Date:** 2026-08-11

## Context

The primary persona is a macOS switcher. Their expectation is: download, open, use. Every Linux packaging format imposes something between the download and the running app — a repository to add, a runtime to install, a permission prompt, a package manager invocation.

The product also bundles a webview engine whose version consistency is the single largest technical risk (ADR-0001), which argues for a format where we control the dependency closure.

## Decision

**AppImage is the reference artifact.** It is what the website links, what CI gates on, and what the support matrix is verified against. Flatpak, `.deb`, and `.rpm` follow post-1.0 as secondary channels built from the same core.

## Consequences

**Positive**
- Download and run. No installation, no repository, no runtime, no root.
- We control the dependency closure, so WebKitGTK is the version we tested against on every distribution.
- One artifact covers the entire support matrix.
- Deleting the file uninstalls the app — a property users trust and other formats do not offer.
- zsync delta updates keep a point release at 5–15 MB despite a ~95 MB artifact, because the bundled libraries do not change.

**Negative**
- **No sandbox.** The app runs unconfined with the user's full privileges. This is stated plainly in the documentation ([10 §9](../10-security-privacy.md#9-appimage-and-sandboxing--an-honest-statement)) rather than glossed. Mitigated by memory-safe parsers, `#![forbid(unsafe_code)]` in every parser crate, WebKit's own process sandbox for hostile content, and the post-1.0 Flatpak for users who want confinement.
- **We own the CVEs of everything we bundle.** A WebKitGTK vulnerability is our release, not the distribution's. This requires monitoring upstream security releases and shipping promptly, and it is a standing operational cost.
- No desktop integration by default. Addressed with a one-time first-run offer that writes a `.desktop` entry and registers `mailto:` ([11 §5.3](../11-packaging-appimage.md#53-first-run-integration-offer)).
- Larger download than a native package.
- glibc floor of 2.35 from the Ubuntu 22.04 build base, which excludes older enterprise distributions.

**Neutral**
- Users who prefer their distribution's packaging get it post-1.0; they are not the persona the format decision optimises for.

## Alternatives considered

**Flatpak as reference.** Sandboxed with a portal-based permission model — genuinely better security, and the direction the Linux desktop is going. Rejected as *reference* on three grounds: it requires `flatpak install` plus a runtime download before first launch, which breaks the thirty-second promise; portal friction around file access and secrets adds real UX cost for a mail client; and the runtime's library versions are outside our control, which reintroduces exactly the WebKitGTK variance the bundle eliminates. Shipped as a secondary channel in 1.1 for users who want the sandbox, and recommended to them explicitly.

**Snap.** Sandboxed, auto-updating, good store presence. Rejected: single-vendor store, mandatory `snapd`, poor reception outside Ubuntu, and well-known theming and portal friction on other distributions.

**Native packages (`.deb`, `.rpm`, AUR) as reference.** Best integration, distribution-managed dependencies. Rejected because it means N build targets, N dependency version matrices, and — decisively — no control over the WebKitGTK version, which reintroduces risk R1 across every supported distribution at once.

**Static binary + a tarball.** Smallest, simplest. Rejected: no icon, no desktop entry, no MIME handling, no update path. It is a worse AppImage.

## Revisit if

Flatpak's install-before-first-launch friction disappears (pre-installed runtimes becoming universal), or AppImage's lack of a sandbox becomes a blocking objection for a significant share of users. In either case Flatpak becomes reference and AppImage becomes secondary — the build pipeline supports both from M0 for exactly this reason.
