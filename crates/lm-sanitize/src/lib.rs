//! Rendering untrusted content — [10 §4](../../../docs/10-security-privacy.md#4-rendering-untrusted-content-fr-103-fr-104).
//!
//! **10 §1's T1 chooses the bytes that go through this crate.** A message
//! sender picks the HTML, the CSS, the URLs and the attachments; nothing here
//! is input the user or the application chose. That is the whole reason 10 §4
//! is six layers and not one.
//!
//! | Layer | Where it lives |
//! | --- | --- |
//! | 1. Parse | `lm-mime`, `#![forbid(unsafe_code)]`, hard limits — already shipped |
//! | 2. Sanitise | [`sanitise`], here |
//! | 3. Isolate | the app: a nested frame on the `lmmail-body:` origin, `sandbox="allow-same-origin"` |
//! | 4. CSP | [`CSP`], here, served as a header by the app's `lmmail-body:` handler |
//! | 5. Scheme control | [`CidRef`]/[`RemoteRef`] here; resolution in the app's handlers |
//! | 6. Interaction | [`LinkRef`] and [`describe_link`] here; the click policy in the app's handler |
//!
//! ⚠ **10 §4 layer 6 says "URL shown on hover" and this does not do that.**
//! The frame is sandboxed without `allow-scripts`, so nothing inside it can
//! report a hover to the parent, and the parent cannot see into a frame on
//! another origin. The substitute that suggests itself — writing the real
//! destination into the link's `title` — does not work either: `ammonia`'s
//! attribute filter can rewrite an attribute that is present but cannot add
//! one, so links without a `title` would get no tooltip while links with one
//! would keep whatever the sender wrote. `title` is therefore stripped, and
//! the destination is shown **at the click** instead, with the homograph check
//! applied. That is a real deviation from the spec and it is recorded rather
//! than quietly satisfied by a tooltip that can lie.
//!
//! This crate owns the layers that are decisions about **bytes**. The app owns
//! the layers that are decisions about **process and origin**, because those
//! need a webview. Splitting them anywhere else would put half a control in a
//! crate that cannot test it.
//!
//! # Why every URL is rewritten, including the ones that would be blocked anyway
//!
//! Layer 4's CSP already says `img-src lmmail-cid: lmmail-remote:`, so an
//! `http:` image left in the document would be refused by the webview. It is
//! still rewritten, because *"the CSP will catch it"* makes the CSP the only
//! defence at the exact point 10 §4 is trying to have more than one. A CSP is
//! a header that can be dropped by a misconfigured response, weakened by a
//! future edit, or unsupported by one WebKit build in the nine-image matrix.
//! The rewrite means the bytes handed to the webview contain no fetchable
//! remote reference at all.
//!
//! # ⚠⚠ `<style>` blocks are removed, contents and all — a deliberate loss
//!
//! 10 §4 allows CSS, *"because mail without CSS is unreadable"*, and names the
//! stylesheet-level attacks to strip: `@import`, `expression()`, `url()` to
//! non-allowlisted schemes, and **attribute selectors combined with background
//! images** — which only exist in a stylesheet, so the spec is plainly
//! contemplating `<style>` blocks and not only `style` attributes.
//!
//! They are dropped anyway, and the reason is worth stating rather than
//! discovering:
//!
//! - `ammonia` sanitises `style` **attributes** — [`Builder::filter_style_properties`]
//!   parses them with `cssparser` and drops invalid declarations and at-rules.
//!   It does **not** sanitise the text content of a `<style>` element.
//! - Sanitising that text would mean extracting it from the document and
//!   parsing it separately — a **second parse of attacker-chosen bytes with a
//!   different parser than the one that produced the tree**. Parser
//!   differentials are the classic way a sanitiser is bypassed: the filter and
//!   the renderer disagree about where the stylesheet ends.
//! - Every exfiltration vector 10 §4 names needs a **fetch**, and every fetch in
//!   CSS is a `url()`. Removing `url()` kills the attribute-selector vector
//!   whatever the selector says. Removing the block removes it by construction.
//!
//! **The cost is real**: mail styled by a `<style>` block renders with the
//! `style` attributes only, so some messages look plainer than the sender
//! intended. That is a rendering regression and it is the trade being made
//! knowingly. Revisiting it means a CSS sanitiser operating on the tree
//! `ammonia` already built, not a regex over extracted text.
//!
//! # ⚠ No global "load remote content" switch, by construction
//!
//! 10 §4: allowlisting is per-sender *"because that is the setting that
//! silently undoes the whole control"*. There is no field in [`Policy`] that
//! turns blocking off, and adding one would be the change to argue about — the
//! absence is the design.
//!
//! [`Builder::filter_style_properties`]: ammonia::Builder::filter_style_properties

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::HashSet;

/// Layer 4 — 10 §4, verbatim.
///
/// ⚠ `default-src 'none'` is the load-bearing clause: every fetch type not
/// named below is denied, so a directive this app forgets to think about fails
/// closed. `script-src` is absent for that reason and not by oversight.
///
/// ⚠ `style-src 'unsafe-inline'` reads alarming and is not a script grant. It
/// permits `style` attributes, which layer 2 has already filtered to a property
/// allowlist that cannot fetch. Without it every message renders unstyled.
pub const CSP: &str = "default-src 'none'; \
                       img-src lmmail-cid: lmmail-remote:; \
                       style-src 'unsafe-inline'; \
                       font-src 'none'; \
                       frame-src 'none'; \
                       connect-src 'none'; \
                       form-action 'none'; \
                       base-uri 'none'; \
                       sandbox allow-same-origin";

/// The scheme the isolated frame is served from — layer 3's "distinct origin".
pub const BODY_SCHEME: &str = "lmmail-body";
/// Layer 5: resolves only to parts of *this* message.
pub const CID_SCHEME: &str = "lmmail-cid";
/// Layer 5: resolves to nothing until the sender is allowlisted.
pub const REMOTE_SCHEME: &str = "lmmail-remote";
/// Layer 6: a click arrives here instead of navigating anywhere.
pub const LINK_SCHEME: &str = "lmmail-link";

/// What the sanitiser is allowed to know about the message it is rendering.
///
/// ⚠ It carries no "allow remote" flag. Blocking is not a decision the
/// rewriter takes — every remote reference becomes a `lmmail-remote:` URL
/// whatever the sender's status, and the **handler** resolves or refuses it.
/// One place decides, and it is the place that can also record the decision.
pub struct Policy {
    /// Which message these URLs may reach into. Part of every rewritten URL, so
    /// a `lmmail-cid:` minted while rendering message 7 cannot address message
    /// 8's parts even if it is replayed.
    pub message_id: i64,
    /// The `Content-ID`s this message actually has parts for, unbracketed.
    ///
    /// ⚠ A `cid:` naming anything else is **dropped, not passed through**.
    /// 10 §4 layer 5 says `lmmail-cid:` resolves only to parts of this message;
    /// minting a URL that the handler will refuse would move that check to
    /// runtime and produce a broken-image icon instead of no image.
    pub cids: HashSet<String>,
}

/// The result of layer 2.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sanitised {
    /// Safe to put inside the isolated frame. Not a whole document — see
    /// [`frame_document`].
    pub html: String,
    /// Distinct remote images referenced. This is what 03 §276's *"Blocked N
    /// remote images"* counts, and the UI shows the notice only when the sender
    /// is not allowlisted.
    pub remote_images: usize,
    /// `cid:` references with no matching part. Reported rather than silently
    /// swallowed: a message full of these is either broken or probing.
    pub dropped_cids: usize,
}

/// Elements dropped **with their contents**.
///
/// ⚠ `tags()` alone removes the tag and keeps the text inside it, which for
/// `<script>` would paste the script source into the document as visible text —
/// harmless but wrong — and for `<style>` would paste the CSS. These have to be
/// content-dropping, and the distinction is the kind that reads as a detail
/// until it is a bug report.
fn drop_with_contents() -> HashSet<&'static str> {
    [
        "script", "style", "iframe", "object", "embed", "form", "noscript", "template", "svg",
        "math",
    ]
    .into_iter()
    .collect()
}

/// `style` properties that survive layer 2.
///
/// ⚠⚠ **Every property that can take a `url()` is absent, and that is the
/// rule.** `background`, `background-image`, `list-style-image`, `cursor`,
/// `border-image`, `content`, `mask`, `filter` and `src` can all fetch, and a
/// fetch from CSS is the exfiltration channel 10 §4 names. An addition here is
/// a security change, not a styling tweak.
fn style_properties() -> HashSet<&'static str> {
    [
        "color",
        "background-color",
        "font",
        "font-family",
        "font-size",
        "font-style",
        "font-weight",
        "font-variant",
        "line-height",
        "letter-spacing",
        "word-spacing",
        "text-align",
        "text-decoration",
        "text-indent",
        "text-transform",
        "vertical-align",
        "white-space",
        "direction",
        "margin",
        "margin-top",
        "margin-right",
        "margin-bottom",
        "margin-left",
        "padding",
        "padding-top",
        "padding-right",
        "padding-bottom",
        "padding-left",
        "border",
        "border-top",
        "border-right",
        "border-bottom",
        "border-left",
        "border-color",
        "border-style",
        "border-width",
        "border-radius",
        "border-collapse",
        "border-spacing",
        "width",
        "height",
        "max-width",
        "max-height",
        "min-width",
        "min-height",
        "display",
        "float",
        "clear",
        "list-style-type",
        "table-layout",
    ]
    .into_iter()
    .collect()
}

/// Layer 2, plus the layer-5 and layer-6 rewrites.
pub fn sanitise(html: &str, policy: &Policy) -> Sanitised {
    // Counters live outside the callback, which `ammonia` requires to be
    // `Fn + Send + Sync + 'static`. Collected by re-walking the OUTPUT rather
    // than by shared mutable state, so what is counted is what actually
    // survived into the document — counting inside the filter would count
    // rewrites `ammonia` then discarded for an unrelated reason.
    let message_id = policy.message_id;
    let cids = policy.cids.clone();

    let cleaned = ammonia::Builder::default()
        .clean_content_tags(drop_with_contents())
        // ⚠⚠ THIS IS A PRE-FILTER, NOT THE POLICY — and the ordering was
        // measured, not assumed. `ammonia` drops URL attributes whose scheme is
        // absent from this set **before** `attribute_filter` runs (lib.rs
        // ~1977 vs ~2263 in 4.1.4). So the schemes this crate intends to
        // REWRITE have to be admitted here, or the rewriter never sees them and
        // every `cid:` and `https:` image silently becomes a bare `<img>`.
        // That is exactly what the first version of this file did.
        //
        // The real decision is [`rewrite`], which is default-deny: anything it
        // does not explicitly handle returns `None`. `javascript:`, `data:` and
        // `vbscript:` are refused in BOTH places — absent here so they never
        // reach the callback, and unhandled there so they would die anyway if
        // this set were ever widened.
        .url_schemes(
            [
                "http",
                "https",
                "cid",
                "mailto",
                "lmmail-cid",
                "lmmail-remote",
                "lmmail-link",
            ]
            .into_iter()
            .collect(),
        )
        // ⚠⚠ `title` IS ABSENT AND THAT IS THE POINT. An earlier version of
        // this file kept it, on the theory that the real destination could be
        // written there so the browser's own tooltip became layer 6's "URL
        // shown on hover". It cannot: `attribute_filter` may rewrite an
        // attribute that exists and may not ADD one, so a link with no `title`
        // gets no tooltip — and a link WITH one keeps a string the sender
        // chose. A tooltip reading `https://yourbank.test/` over a link to
        // `https://evil.test/` is worse than no tooltip at all, so the
        // attribute is dropped outright. What layer 6 actually does is in
        // `describe_link` and the app's handler: the destination is shown at
        // the moment of the click, which is when the decision is taken.
        .generic_attributes(["style", "dir", "lang", "align"].into_iter().collect())
        .filter_style_properties(style_properties())
        .link_rel(Some("noopener noreferrer nofollow"))
        .strip_comments(true)
        .attribute_filter(move |element, attribute, value| {
            rewrite(&cids, message_id, element, attribute, value)
        })
        .clean(html)
        .to_string();

    // Count what survived.
    let remote_images = distinct_scheme_refs(&cleaned, REMOTE_SCHEME);
    let dropped_cids = count_cid_refs(html) - distinct_scheme_refs(&cleaned, CID_SCHEME);

    Sanitised {
        html: cleaned,
        remote_images,
        dropped_cids,
    }
}

/// The single place an attacker-chosen URL becomes an application URL.
fn rewrite<'u>(
    cids: &HashSet<String>,
    message_id: i64,
    element: &str,
    attribute: &str,
    value: &'u str,
) -> Option<Cow<'u, str>> {
    // ⚠ Event handlers are gone before this runs — they are not in any
    // allowlist — but `srcset`, `ping`, `formaction`, `background` and
    // `dynsrc` are URL-bearing attributes that are easy to forget precisely
    // because they are rare. Refusing anything not explicitly handled is the
    // only version of this that is safe to leave alone for a year.
    let url_bearing = matches!(
        attribute,
        "src"
            | "href"
            | "srcset"
            | "ping"
            | "formaction"
            | "action"
            | "background"
            | "dynsrc"
            | "lowsrc"
            | "poster"
            | "data"
            | "codebase"
            | "cite"
            | "longdesc"
    );
    if attribute == "style" {
        return Some(Cow::Owned(scrub_css(value)));
    }

    if !url_bearing {
        return Some(Cow::Borrowed(value));
    }

    // `srcset` and friends carry SEVERAL URLs in one attribute with their own
    // grammars. Rather than write a parser for each, drop them: none is needed
    // to render mail, and a half-parsed multi-URL attribute is the shape of a
    // bypass.
    if !matches!(attribute, "src" | "href") {
        return None;
    }

    let trimmed = value.trim();
    let lowered = trimmed.to_ascii_lowercase();

    if let Some(rest) = lowered.strip_prefix("cid:") {
        // ⚠ The comparison is on the LOWERCASED copy but the value taken is
        // from the original, because a Content-ID is case-sensitive and only
        // the scheme is not.
        let cid = trimmed[4..].trim_matches(['<', '>']).to_string();
        let _ = rest;
        if !cids.contains(&cid) {
            return None;
        }
        return Some(Cow::Owned(CidRef { message_id, cid }.to_url()));
    }

    if lowered.starts_with("http://") || lowered.starts_with("https://") {
        return Some(Cow::Owned(match (element, attribute) {
            // A remote image: layer 5's blocked-by-default fetch.
            ("img", "src") => RemoteRef {
                message_id,
                url: trimmed.to_string(),
            }
            .to_url(),
            // A link: layer 6's interception point. Navigating the frame to
            // this scheme lands in the app's handler, which is how a click is
            // caught without a script inside a sandboxed frame.
            (_, "href") => LinkRef {
                message_id,
                url: trimmed.to_string(),
            }
            .to_url(),
            // Any other remote reference has no reason to exist in mail.
            _ => return None,
        }));
    }

    if lowered.starts_with("mailto:") {
        return Some(Cow::Owned(
            LinkRef {
                message_id,
                url: trimmed.to_string(),
            }
            .to_url(),
        ));
    }

    // Everything else — `javascript:`, `data:`, `vbscript:`, `file:`, relative
    // URLs with no base, and anything unrecognised. ⚠ Relative URLs are
    // dropped rather than resolved: there is no base to resolve against, and
    // `url_relative`'s default would otherwise make one up.
    None
}

/// Declaration-level scrub of a `style` attribute.
///
/// ⚠⚠ **`ammonia`'s `filter_style_properties` is not sufficient on its own,
/// and this was measured rather than reasoned about.** It allowlists property
/// NAMES and normalises the declarations with `cssparser`; it does not judge
/// VALUES. `width` is a perfectly ordinary property to allow, and
/// `style="width:expression(alert(1))"` survived a property allowlist
/// containing it — reduced to `width:expression(alert()`, which is mangled but
/// still carries the token. The first version of this file shipped that.
///
/// So the value is filtered here as well. ⚠ The two overlap heavily and that
/// was MEASURED rather than assumed: `perturb-sanitize.sh` shows each of them
/// is individually survivable — remove this scrub and the property allowlist
/// still drops the cases, remove the property allowlist and this scrub still
/// does — and only removing BOTH lets `expression(` through. That is what
/// defence in depth looks like from the inside, and it is why the harness has
/// one row for the pair rather than a row each: a row that cannot fail is not
/// a control. This removes declarations by what they *do*; the allowlist
/// removes them by what they *are*.
///
/// A whole declaration is dropped rather than repaired. Repairing a hostile
/// value means deciding what it "meant", and that is the sanitiser writing
/// attacker-influenced CSS on their behalf.
fn scrub_css(value: &str) -> String {
    // ⚠ Lower-cased for the comparison only. CSS keywords are
    // case-insensitive and `EXPRESSION(` is the same function as
    // `expression(` — a case-sensitive check here is a one-character bypass.
    const FORBIDDEN: &[&str] = &[
        "url(",
        "expression(",
        "javascript:",
        "vbscript:",
        "behavior",
        "-moz-binding",
        "@import",
        "image-set(",
        "src(",
        "element(",
        "\\",
        "&#",
    ];
    value
        .split(';')
        .filter(|decl| {
            let low = decl.to_ascii_lowercase();
            // ⚠ Whitespace is stripped before the comparison because CSS
            // permits it inside a function's parentheses: `url (x)` is not a
            // valid function token, but `expression\n(x)` and `url\t(x)` are
            // accepted by enough engines to be worth refusing.
            let tight: String = low.chars().filter(|c| !c.is_whitespace()).collect();
            !FORBIDDEN.iter().any(|f| tight.contains(f))
        })
        .collect::<Vec<_>>()
        .join(";")
}

// ---------------------------------------------------------------------------
// The three application URL forms — layers 5 and 6
// ---------------------------------------------------------------------------
//
// ⚠⚠ Minting and parsing live in the same file, on purpose. The sanitiser
// writes these URLs and the app's protocol handlers read them; if the two
// spellings were written twice they would eventually disagree, and a
// disagreement here is a handler that resolves something the rewriter did not
// mean or refuses something it did. Every type below round-trips in a test.

/// `lmmail-cid://m<message_id>/<content-id>`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CidRef {
    pub message_id: i64,
    pub cid: String,
}

/// `lmmail-remote://m<message_id>/<hex of the original URL>`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRef {
    pub message_id: i64,
    pub url: String,
}

/// `lmmail-link://m<message_id>/<hex of the original URL>`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRef {
    pub message_id: i64,
    pub url: String,
}

/// The host every application URL uses.
///
/// ⚠⚠ **Constant, with the message id in the PATH instead — and the first
/// version of this file put the id in the host.** Tauri's own documentation
/// for `register_uri_scheme_protocol` says a custom-scheme page gets a
/// different Origin per platform: `scheme://localhost/path` on Linux and
/// macOS, `http://scheme.localhost/path` on Windows. The host is not ours to
/// choose, so an id kept there is an id the webview rewrites out from under
/// the handler — and `CidRef::parse` would then refuse every real request.
///
/// ⚠ The viewport rig did not catch this and could not: the message it
/// rendered had no `cid:` image, so only `lmmail-body:` was exercised — and
/// that URL is built in `lm-app`, where the id was already in the path.
/// `perturb-sanitize.sh` caught it, by finding that every case in
/// `a_malformed_application_url_is_refused` was being rejected for the wrong
/// reason and so the test could not fail.
///
/// 10 §4 layer 3's isolation is unaffected: an origin is scheme plus host, and
/// `lmmail-body:` is a different SCHEME from the app's.
const URL_HOST: &str = "localhost";

/// Hex, not percent-encoding or base64.
///
/// ⚠ Percent-encoding a URL and putting it in the path of another URL is a
/// double-decoding bug waiting to happen: whichever layer decodes twice turns
/// `%252e%252e` into `..`. Hex has no reserved characters, no case ambiguity
/// we do not control, and nothing in the path that a URL parser will normalise.
/// Base64url would also work; hex is unmistakable when read in a log.
fn to_hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(s: &str) -> Option<String> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().chunks(2) {
        out.push(u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?);
    }
    String::from_utf8(out).ok()
}

impl CidRef {
    pub fn to_url(&self) -> String {
        format!(
            "{CID_SCHEME}://{URL_HOST}/m{}/{}",
            self.message_id,
            to_hex(&self.cid)
        )
    }

    /// ⚠ Returns `None` for anything that is not exactly this shape. A handler
    /// that guessed at a malformed URL would be guessing about which message's
    /// parts to open.
    pub fn parse(url: &str) -> Option<Self> {
        let (message_id, path) = split(url, CID_SCHEME)?;
        Some(CidRef {
            message_id,
            cid: from_hex(&path)?,
        })
    }
}

impl RemoteRef {
    pub fn to_url(&self) -> String {
        format!(
            "{REMOTE_SCHEME}://{URL_HOST}/m{}/{}",
            self.message_id,
            to_hex(&self.url)
        )
    }

    pub fn parse(url: &str) -> Option<Self> {
        let (message_id, path) = split(url, REMOTE_SCHEME)?;
        Some(RemoteRef {
            message_id,
            url: from_hex(&path)?,
        })
    }
}

impl LinkRef {
    pub fn to_url(&self) -> String {
        format!(
            "{LINK_SCHEME}://{URL_HOST}/m{}/{}",
            self.message_id,
            to_hex(&self.url)
        )
    }

    pub fn parse(url: &str) -> Option<Self> {
        let (message_id, path) = split(url, LINK_SCHEME)?;
        Some(LinkRef {
            message_id,
            url: from_hex(&path)?,
        })
    }
}

/// `<scheme>://<any host>/m<id>/<hex>` → `(id, hex)`.
///
/// ⚠ Written by hand rather than with `Url::parse`, and the reason is
/// specific: `url` normalises unknown schemes as opaque and its `host_str` is
/// `None` for them, so the message id would have to be dug out of the path
/// anyway — and a parser that is doing something different from what its name
/// suggests is worse than none. WebKit hands the handler the URL it was given.
fn split(url: &str, scheme: &str) -> Option<(i64, String)> {
    let rest = url.strip_prefix(scheme)?.strip_prefix("://")?;
    // ⚠ The host is SKIPPED, not checked — the webview chooses it. See
    // [`URL_HOST`]. Everything that matters is in the path.
    let (_host, path) = rest.split_once('/')?;
    // A query or fragment is not part of the address and is not silently
    // ignored: ignoring bytes somebody chose is how a handler ends up
    // resolving something the rewriter never minted.
    if path.contains('?') || path.contains('#') {
        return None;
    }
    let (id, hex) = path.split_once('/')?;
    let message_id = id.strip_prefix('m')?.parse().ok()?;
    // Exactly two segments. A third would mean the handler ignoring one.
    if hex.contains('/') {
        return None;
    }
    Some((message_id, hex.to_string()))
}

// ---------------------------------------------------------------------------
// Layer 6 — what the user is told before a link opens
// ---------------------------------------------------------------------------

/// A link's destination, rendered for a human to judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkDisplay {
    /// The URL as it will actually be opened.
    pub url: String,
    /// The host in its punycode form — what the resolver will use.
    pub ascii_host: Option<String>,
    /// The host as it renders. Differs from `ascii_host` exactly when the name
    /// is internationalised.
    pub unicode_host: Option<String>,
    /// ⚠ True when the two differ, which is 10 §4's homograph check. It is not
    /// a verdict — plenty of legitimate mail links to IDN hosts — it is the
    /// fact the UI has to show, because `аpple.com` with a Cyrillic а is
    /// pixel-identical to `apple.com` and only the punycode says so.
    pub is_internationalised: bool,
}

/// Describes where a `lmmail-link:` actually goes.
pub fn describe_link(url: &str) -> LinkDisplay {
    let parsed = url::Url::parse(url).ok();
    let ascii = parsed
        .as_ref()
        .and_then(|u| u.host_str().map(str::to_string));
    // `url` stores the punycode form; the display form comes back through the
    // same crate's IDNA so there is one implementation, not two.
    let unicode = ascii.as_deref().map(|h| {
        let (decoded, _) = idna::domain_to_unicode(h);
        decoded
    });
    let is_internationalised = matches!((&ascii, &unicode), (Some(a), Some(u)) if a != u);
    LinkDisplay {
        url: url.to_string(),
        ascii_host: ascii,
        unicode_host: unicode,
        is_internationalised,
    }
}

// ---------------------------------------------------------------------------
// The frame document — layer 3's payload
// ---------------------------------------------------------------------------

/// Wraps sanitised HTML in the minimal document the isolated frame loads.
///
/// ⚠ The `<meta http-equiv="Content-Security-Policy">` here is a **second**
/// copy of layer 4, not the primary one: the header served by the
/// `lmmail-body:` handler is what enforces it, because a meta tag is inside
/// the document an attacker partly controls and a header is not. Both are
/// present so that a response served without the header still fails closed.
/// ⚠⚠ `dark` is passed in and NOT inferred from `prefers-color-scheme`. 03
/// §2.1 gives the app three viewing modes the *user* selects — light, dark and
/// OLED — and they are independent of the desktop's preference. A frame styled
/// from the media query would render light-on-dark text inside a light window
/// for anyone whose app theme disagrees with their system theme, which is
/// invisible text rather than a cosmetic mismatch.
pub fn frame_document(body_html: &str, dark: bool) -> String {
    let (fg, link) = if dark {
        ("#e8e8ea", "#6ea8fe")
    } else {
        ("#101014", "#0b57d0")
    };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{CSP}\">\
         <style>html,body{{margin:0;padding:0;font:13px/1.5 system-ui,sans-serif;\
         color:{fg};background:transparent;word-wrap:break-word}}\
         a{{color:{link}}}img{{max-width:100%;height:auto}}\
         table{{max-width:100%}}pre{{white-space:pre-wrap;font:inherit;margin:0}}\
         </style></head><body>{body_html}</body></html>"
    )
}

/// Distinct URLs using `scheme:` in the sanitised output.
fn distinct_scheme_refs(html: &str, scheme: &str) -> usize {
    let needle = format!("{scheme}://");
    let mut seen = HashSet::new();
    let mut rest = html;
    while let Some(i) = rest.find(&needle) {
        let tail = &rest[i..];
        let end = tail.find(['"', '\'', ' ', '>', ')']).unwrap_or(tail.len());
        seen.insert(&tail[..end]);
        rest = &tail[end..];
    }
    seen.len()
}

/// `cid:` references in the INPUT, however they are spelled.
fn count_cid_refs(html: &str) -> usize {
    let lower = html.to_ascii_lowercase();
    let mut seen = HashSet::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find("cid:") {
        let start = from + i;
        // Only when it begins an attribute value, so the word "cid:" in prose
        // is not counted as a reference.
        let before = lower[..start].trim_end().chars().last();
        if matches!(before, Some('"') | Some('\'') | Some('=')) {
            let tail = &lower[start..];
            let end = tail.find(['"', '\'', ' ', '>']).unwrap_or(tail.len());
            seen.insert(&lower[start..start + end]);
        }
        from = start + 4;
    }
    seen.len()
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        Policy {
            message_id: 7,
            cids: ["logo@example.com".to_string()].into_iter().collect(),
        }
    }

    fn clean(html: &str) -> String {
        sanitise(html, &policy()).html
    }

    /// 10 §4 layer 2 lists what must go. This walks that list.
    ///
    /// ⚠ Each case asserts the dangerous token is **absent from the output**,
    /// not that the output equals some expected string. An equality assertion
    /// pins today's serialisation and goes red on a harmless `ammonia` upgrade;
    /// absence is the property the spec actually states.
    #[test]
    fn layer_2_removes_everything_10_section_4_names() {
        let cases: &[(&str, &str)] = &[
            ("<script>alert(1)</script>", "alert"),
            ("<p onclick=\"steal()\">x</p>", "onclick"),
            ("<p onmouseover=alert(1)>x</p>", "onmouseover"),
            ("<iframe src=\"https://evil.test/\"></iframe>", "iframe"),
            ("<object data=\"x.swf\"></object>", "object"),
            ("<embed src=\"x.swf\">", "embed"),
            ("<form action=\"https://evil.test/\"><input></form>", "form"),
            ("<a href=\"javascript:alert(1)\">x</a>", "javascript"),
            ("<img src=\"data:text/html;base64,PHNjcmlwdD4=\">", "data:"),
            ("<a href=\"vbscript:msgbox\">x</a>", "vbscript"),
            (
                "<p style=\"width:expression(alert(1))\">x</p>",
                "expression",
            ),
            // Case and whitespace variants. ⚠ These do NOT demonstrate that
            // `scrub_css`'s folding is load-bearing, and an earlier version of
            // this comment claimed they did. Measured with a probe: with the
            // folding removed, `ammonia`'s own `filter_style_properties` drops
            // every one of them anyway — `WIDTH:EXPRESSION(…)` is not a valid
            // declaration and `background` is not an allowed property. They are
            // here as assertions of the PROPERTY (these must not survive),
            // which is worth having whichever layer enforces it.
            (
                "<p style=\"WIDTH:EXPRESSION(alert(1))\">x</p>",
                "expression",
            ),
            (
                "<p style=\"width: expression (alert(1))\">x</p>",
                "expression",
            ),
            (
                "<p style=\"background:URL(https://evil.test/)\">x</p>",
                "evil.test",
            ),
            (
                "<style>@import url(https://evil.test/x.css);</style>",
                "@import",
            ),
            (
                "<style>a[href^=s]{background:url(https://evil.test/)}</style>",
                "evil.test",
            ),
            (
                "<p style=\"background-image:url(https://evil.test/p.gif)\">x</p>",
                "evil.test",
            ),
            (
                "<p style=\"behavior:url(#default#time2)\">x</p>",
                "behavior",
            ),
            ("<base href=\"https://evil.test/\">", "evil.test"),
            (
                "<meta http-equiv=refresh content=\"0;url=https://evil.test/\">",
                "evil.test",
            ),
            ("<svg><script>alert(1)</script></svg>", "alert"),
            (
                "<a href=\"/x\" ping=\"https://evil.test/p\">x</a>",
                "evil.test",
            ),
            ("<img srcset=\"https://evil.test/1x.png 1x\">", "evil.test"),
            (
                "<body background=\"https://evil.test/b.png\">x</body>",
                "evil.test",
            ),
        ];
        for (input, forbidden) in cases {
            let out = clean(input);
            assert!(
                !out.to_ascii_lowercase().contains(forbidden),
                "{forbidden:?} survived {input:?} as {out:?}"
            );
        }
    }

    /// ⚠⚠ The case a `<script>`-stripping sanitiser gets wrong by removing the
    /// TAG and keeping its text: the script source becomes visible prose. Same
    /// for `<style>`, where the CSS would be printed into the message.
    #[test]
    fn script_and_style_lose_their_contents_not_just_their_tags() {
        let out = clean("<p>before</p><script>var secret = 1;</script><p>after</p>");
        assert!(out.contains("before") && out.contains("after"));
        assert!(
            !out.contains("secret"),
            "script source rendered as text: {out}"
        );

        let out = clean("<style>p{color:red}</style><p>body</p>");
        assert!(out.contains("body"));
        assert!(!out.contains("color:red"), "css rendered as text: {out}");
    }

    #[test]
    fn a_cid_reference_to_a_real_part_becomes_a_scheme_url_for_this_message() {
        let out = clean("<img src=\"cid:logo@example.com\">");
        let want = CidRef {
            message_id: 7,
            cid: "logo@example.com".into(),
        }
        .to_url();
        assert!(out.contains(&want), "{out}");
    }

    /// 10 §4 layer 5: `lmmail-cid:` resolves only to parts of *this* message.
    /// A reference to a part that does not exist is dropped at layer 2, so the
    /// handler is never asked — a URL minted for a part we know is absent would
    /// move the check to runtime and render a broken-image icon.
    #[test]
    fn a_cid_reference_to_a_part_this_message_does_not_have_is_dropped() {
        let s = sanitise("<img src=\"cid:not-here@example.com\">", &policy());
        assert!(!s.html.contains(CID_SCHEME), "{}", s.html);
        assert_eq!(s.dropped_cids, 1);
    }

    #[test]
    fn remote_images_are_rewritten_and_counted() {
        let s = sanitise(
            "<img src=\"https://tracker.test/a.gif\"><img src=\"http://tracker.test/b.gif\">\
             <img src=\"https://tracker.test/a.gif\">",
            &policy(),
        );
        assert!(!s.html.contains("https://tracker.test"), "{}", s.html);
        assert_eq!(
            s.remote_images, 2,
            "distinct URLs, not occurrences: {}",
            s.html
        );
        let back = RemoteRef::parse(
            s.html
                .split("src=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap(),
        )
        .expect("not a remote ref");
        assert_eq!(back.message_id, 7);
        assert!(back.url.ends_with("a.gif"));
    }

    /// ⚠ The rewrite happens even though layer 4's CSP would refuse an `http:`
    /// image anyway. If the bytes handed to the webview still contained a
    /// fetchable remote URL, the CSP would be the ONLY thing between a message
    /// and a tracking pixel — which is the arrangement 10 §4's six layers exist
    /// to avoid.
    #[test]
    fn no_fetchable_remote_url_survives_into_the_document_at_all() {
        let s = sanitise(
            "<img src=https://a.test/1.gif><a href=https://b.test/><img src='//c.test/2.gif'>\
             <img src=\"HTTPS://D.TEST/3.gif\">",
            &policy(),
        );
        let low = s.html.to_ascii_lowercase();
        for host in ["a.test", "b.test", "c.test", "d.test"] {
            assert!(
                !low.contains(&format!("//{host}")),
                "{host} is still fetchable: {}",
                s.html
            );
        }
    }

    #[test]
    fn links_are_rewritten_so_a_click_reaches_the_handler_rather_than_the_network() {
        let out = clean("<a href=\"https://example.test/path?q=1\">click</a>");
        assert!(out.contains(LINK_SCHEME), "{out}");
        let url = out
            .split("href=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        assert_eq!(
            LinkRef::parse(url).unwrap().url,
            "https://example.test/path?q=1"
        );
    }

    #[test]
    fn every_application_url_round_trips() {
        // ⚠ The point of minting and parsing in one file. Anything that goes
        // in has to come back out — including the characters that make a URL
        // parser interesting.
        for s in [
            "https://example.test/a?b=c#d",
            "mailto:a@b.test",
            "https://exämple.test/ünicode",
            "https://example.test/a b c",
            "https://example.test/%2e%2e/",
            "",
        ] {
            let c = CidRef {
                message_id: 42,
                cid: s.into(),
            };
            assert_eq!(CidRef::parse(&c.to_url()).as_ref(), Some(&c), "{s:?}");
            let r = RemoteRef {
                message_id: 42,
                url: s.into(),
            };
            assert_eq!(RemoteRef::parse(&r.to_url()).as_ref(), Some(&r), "{s:?}");
            let l = LinkRef {
                message_id: 42,
                url: s.into(),
            };
            assert_eq!(LinkRef::parse(&l.to_url()).as_ref(), Some(&l), "{s:?}");
        }
    }

    /// ⚠ A malformed application URL is refused rather than guessed at. The
    /// handler that receives one is about to decide *which message's parts to
    /// open*, and there is no safe guess.
    #[test]
    fn a_malformed_application_url_is_refused() {
        for bad in [
            "lmmail-cid://localhost/m7",              // no payload
            "lmmail-cid:/localhost/m7/6c6f676f",      // one slash
            "lmmail-cid://localhost/7/6c6f676f",      // id without the m
            "lmmail-cid://localhost/m7/6c6f676",      // odd-length hex
            "lmmail-cid://localhost/m7/zzzz",         // not hex
            "lmmail-cid://localhost/m7/6c6f676f?x=1", // a query nobody honours
            "lmmail-cid://localhost/m7/6c6f676f#f",
            "lmmail-remote://localhost/m7/6c6f676f", // right shape, wrong scheme
            "lmmail-cid://localhost/m-/6c6f676f",
            "lmmail-cid://localhost/m7/6c6f676f/more", // a segment too many
        ] {
            assert_eq!(CidRef::parse(bad), None, "{bad:?} was accepted");
        }
    }

    /// A `lmmail-cid:` minted while rendering message 7 addresses message 7.
    /// Replaying it against another message is not something the URL can
    /// express — the id is in the URL, and the handler compares it.
    #[test]
    fn an_application_url_names_the_message_it_was_minted_for() {
        let out = sanitise("<img src=\"cid:logo@example.com\">", &policy()).html;
        let url = out
            .split("src=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        assert_eq!(CidRef::parse(url).unwrap().message_id, 7);
    }

    #[test]
    fn style_attributes_survive_but_only_for_properties_that_cannot_fetch() {
        let out = clean("<p style=\"color:red;background-image:url(https://evil.test/)\">x</p>");
        assert!(out.contains("color"), "all styling was lost: {out}");
        assert!(!out.contains("evil.test"), "{out}");
        assert!(!out.contains("background-image"), "{out}");
    }

    /// ⚠ A sender-chosen `title` is a tooltip that can name a host the link
    /// does not go to, which is a phishing aid rather than a UI affordance. It
    /// is stripped. See the layer 6 note in the module docs for why this is
    /// not replaced with the real destination instead.
    #[test]
    fn a_sender_supplied_tooltip_does_not_survive() {
        let out = clean("<a href=\"https://evil.test/\" title=\"https://yourbank.test/\">x</a>");
        assert!(
            !out.contains("yourbank.test"),
            "the sender's tooltip survived and it can lie: {out}"
        );
        assert!(!out.contains("title="), "{out}");
        // The link itself still works — it is the tooltip that goes.
        assert!(out.contains(LINK_SCHEME), "{out}");
    }

    /// The homograph fact, not a verdict. `аpple` here begins with Cyrillic а.
    #[test]
    fn describe_link_reports_internationalised_hosts_in_punycode() {
        let d = describe_link("https://\u{0430}pple.test/login");
        assert_eq!(d.ascii_host.as_deref(), Some("xn--pple-43d.test"));
        assert!(d.is_internationalised, "{d:?}");

        let plain = describe_link("https://apple.test/login");
        assert_eq!(plain.ascii_host.as_deref(), Some("apple.test"));
        assert!(!plain.is_internationalised, "{plain:?}");
    }

    #[test]
    fn the_csp_denies_by_default_and_grants_no_script() {
        assert!(CSP.starts_with("default-src 'none'"));
        assert!(
            !CSP.contains("script-src"),
            "a script grant appeared: {CSP}"
        );
        assert!(!CSP.contains("unsafe-eval"));
        assert!(CSP.contains("img-src lmmail-cid: lmmail-remote:"));
        assert!(CSP.contains("connect-src 'none'"));
        // The document carries a copy so a response served without the header
        // still fails closed.
        assert!(frame_document("x", true).contains(CSP));
        assert!(frame_document("x", false).contains(CSP));
    }

    /// ⚠ The app's three viewing modes are user-selected and independent of
    /// the desktop's preference (03 §2.1), so the frame cannot infer its
    /// colours from `prefers-color-scheme`. Getting this wrong is not a
    /// cosmetic mismatch: it is a message rendered in text the same colour as
    /// its background.
    #[test]
    fn the_frame_document_takes_its_colours_from_the_apps_theme() {
        let d = frame_document("<p>x</p>", true);
        let l = frame_document("<p>x</p>", false);
        assert_ne!(d, l, "both themes produced the same document");
        assert!(d.contains("#e8e8ea") && !d.contains("#101014"));
        assert!(l.contains("#101014") && !l.contains("#e8e8ea"));
        assert!(
            !d.contains("prefers-color-scheme") && !l.contains("prefers-color-scheme"),
            "the media query would disagree with the app's own theme"
        );
    }

    /// ⚠ Ordinary mail has to survive all of this, or the layers get turned
    /// off. This is the regression test for over-stripping.
    #[test]
    fn ordinary_mail_still_renders() {
        let out = clean(
            "<div><h2>Quarterly update</h2><p><b>Bold</b> and <i>italic</i> and \
             <a href=\"https://example.test/report\">a link</a>.</p>\
             <ul><li>one</li><li>two</li></ul>\
             <table><tr><td style=\"padding:4px\">cell</td></tr></table>\
             <blockquote>quoted</blockquote></div>",
        );
        for kept in [
            "Quarterly update",
            "<b>",
            "<i>",
            "<ul>",
            "<li>",
            "<table>",
            "blockquote",
            "cell",
        ] {
            assert!(out.contains(kept), "{kept} was stripped: {out}");
        }
        assert!(out.contains("a link"));
    }

    /// Malformed markup is where sanitisers get bypassed, because the filter
    /// and the renderer recover differently. `ammonia` is html5ever, which
    /// recovers the way a browser does — this asserts that holds for the
    /// classic shapes rather than assuming it.
    #[test]
    fn broken_markup_does_not_smuggle_anything_through() {
        for input in [
            "<scr<script>ipt>alert(1)</script>",
            "<img src=\"x\" onerror=\"alert(1)\"",
            "<<SCRIPT>alert(1);//<</SCRIPT>",
            "<p>a<!--<script>alert(1)</script>-->b</p>",
            "<a href=\"jav&#x09;ascript:alert(1)\">x</a>",
            "<a href=\" javascript:alert(1)\">x</a>",
            "<a href=\"JaVaScRiPt:alert(1)\">x</a>",
            "<div><style><img src=x onerror=alert(1)></style></div>",
        ] {
            let out = clean(input).to_ascii_lowercase();
            // ⚠ The assertion is on EXECUTABLE constructs, not on the string
            // `alert(1)`. `<scr<script>ipt>` recovers, in html5ever exactly as
            // in a browser, to the visible text `ipt>alert(1)` — which is
            // inert prose and the correct outcome. An earlier draft asserted
            // the literal was absent and went red on output that was right;
            // asserting "the scary substring is gone" instead of "nothing can
            // run" is how a sanitiser test ends up measuring the wrong thing.
            for token in [
                "<script",
                "javascript:",
                "onerror",
                "onclick",
                "<iframe",
                "<object",
            ] {
                assert!(!out.contains(token), "{input:?} produced {out:?}");
            }
        }
    }

    #[test]
    fn an_empty_or_text_only_body_is_not_an_error() {
        assert_eq!(sanitise("", &policy()), Sanitised::default());
        let s = sanitise("just some text", &policy());
        assert_eq!(s.html, "just some text");
        assert_eq!(s.remote_images, 0);
    }
}
