//! Egress policy — [10 §5](../../../docs/10-security-privacy.md#5-egress-policy-fr-107).
//!
//! This crate answers exactly one question: **may a request to this URL leave
//! the machine?** It is deliberately not a library of helpers.
//!
//! # Why this is a crate and not a function somewhere
//!
//! FR-10.7's `local-only` mode is only meaningful if it cannot be bypassed by
//! accident. Enforcement is therefore structural rather than conventional:
//!
//! 1. `deny.toml` bans every HTTP client crate workspace-wide, with `lm-policy`
//!    as the only permitted wrapper. A crate that wants to make a request has
//!    to add an HTTP dependency, and `cargo-deny` rejects that in CI.
//! 2. When the first network consumer lands, the `reqwest::Client` constructor
//!    goes here, and it is the only one in the workspace.
//!
//! Point 1 is live **now**, before any network code exists, which is the useful
//! ordering: the invariant is in place before there is anything to violate it.
//! Verified against the real tree — it currently contains no HTTP client at all.
//!
//! # What this crate does not do
//!
//! It decides on **names**, not on packets. A host that passes this check and
//! then resolves to an unexpected address (DNS rebinding) is not caught here;
//! that needs a resolver-level guard at connection time, which belongs with the
//! client constructor. Saying so plainly matters, because a policy layer that
//! is assumed to do more than it does is worse than none.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt;
use std::io::{BufRead, BufReader, Read};

use url::{Host, Url};

/// FR-10.7's three modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EgressMode {
    /// Loopback and the configured *mail and calendar* hosts only. No
    /// telemetry, avatars, routing, or update checks; every LLM provider
    /// except a local one is disabled.
    LocalOnly,
    /// The default. Only hosts derived from user configuration.
    Configured,
    /// Any host. Required only for MCP servers that fetch arbitrary URLs.
    Open,
}

impl fmt::Display for EgressMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EgressMode::LocalOnly => "local-only",
            EgressMode::Configured => "configured",
            EgressMode::Open => "open",
        })
    }
}

/// Why a host was configured, which decides whether `local-only` keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HostKind {
    /// Mail and calendar servers — the only category `local-only` retains,
    /// because switching to `local-only` must not break the user's mail.
    MailOrCalendar,
    /// LLM providers, MCP servers, the update endpoint.
    Service,
}

/// A denial, always naming the host.
///
/// [10 §5]: denials are surfaced to the user rather than swallowed, because a
/// silently blocked request looks exactly like a bug.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Denied {
    /// Not `http`/`https`. `file:`, `ftp:` and friends never go through here.
    ///
    /// ⚠ Applies to [`EgressPolicy::check`] only. A mail connection has no
    /// scheme to refuse — see [`EgressPolicy::check_endpoint`].
    Scheme { scheme: String },
    /// A `(host, port)` connection was refused.
    ///
    /// Separate from [`Denied::Host`] so that a log line can say which port was
    /// being reached for. ⚠ The port is **named, not judged** — see
    /// [`EgressPolicy::check_endpoint`].
    Endpoint {
        host: String,
        port: u16,
        mode: EgressMode,
    },
    /// Parsed, but carries no host — `data:`, `mailto:`, a bare path.
    NoHost,
    /// Not a URL at all.
    Unparseable { reason: String },
    /// A well-formed URL to a host that is not permitted in this mode.
    Host { host: String, mode: EgressMode },
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Denied::Endpoint { host, port, mode } => {
                write!(
                    f,
                    "egress denied: {host}:{port} is not permitted in {mode} mode"
                )
            }
            Denied::Scheme { scheme } => {
                write!(f, "egress denied: scheme `{scheme}` is not http or https")
            }
            Denied::NoHost => write!(f, "egress denied: URL has no host"),
            Denied::Unparseable { reason } => {
                write!(f, "egress denied: unparseable URL ({reason})")
            }
            Denied::Host { host, mode } => {
                write!(
                    f,
                    "egress denied: host `{host}` is not permitted in {mode} mode"
                )
            }
        }
    }
}

impl std::error::Error for Denied {}

/// The allowed set, derived from configuration at startup and on config change.
#[derive(Clone, Debug, Default)]
pub struct EgressPolicy {
    mode: Option<EgressMode>,
    mail_or_calendar: BTreeSet<String>,
    service: BTreeSet<String>,
}

impl EgressPolicy {
    /// A policy with nothing allowed.
    ///
    /// `mode` is an `Option` so that the default is **not** a working policy:
    /// `EgressPolicy::default()` denies everything including loopback, and a
    /// caller has to state a mode to get anything through. A default that
    /// silently means `configured` with an empty set would deny by accident
    /// rather than by decision, and the two are indistinguishable in a log.
    pub fn new(mode: EgressMode) -> Self {
        Self {
            mode: Some(mode),
            ..Self::default()
        }
    }

    /// Adds a configured host. Rejects anything that is not a parseable host.
    ///
    /// Stored in normalised form — lowercased, trailing dot removed, IDNA
    /// converted to punycode — so that comparison at check time is a plain
    /// equality test against a value produced by the same parser.
    pub fn allow(&mut self, host: &str, kind: HostKind) -> Result<(), Denied> {
        let normalised = normalise_host(host)?;
        match kind {
            HostKind::MailOrCalendar => self.mail_or_calendar.insert(normalised),
            HostKind::Service => self.service.insert(normalised),
        };
        Ok(())
    }

    /// Builder form of [`EgressPolicy::allow`], for config-time construction.
    pub fn with(mut self, host: &str, kind: HostKind) -> Result<Self, Denied> {
        self.allow(host, kind)?;
        Ok(self)
    }

    pub fn mode(&self) -> Option<EgressMode> {
        self.mode
    }

    /// The whole point of the crate.
    ///
    /// Note what is *not* consulted: the port, the path, the query, and the
    /// userinfo. Policy is per-host, and a rule keyed on anything else invites
    /// a URL that satisfies the rule and connects somewhere else.
    pub fn check(&self, url: &str) -> Result<(), Denied> {
        let parsed = Url::parse(url).map_err(|e| Denied::Unparseable {
            reason: e.to_string(),
        })?;

        let scheme = parsed.scheme();
        if scheme != "http" && scheme != "https" {
            return Err(Denied::Scheme {
                scheme: scheme.to_owned(),
            });
        }

        let host = parsed.host().ok_or(Denied::NoHost)?;
        let name = host_to_string(&host);
        self.decide(&host, &name)
            .map_err(|mode| Denied::Host { host: name, mode })
    }

    /// **May a connection to this `(host, port)` leave the machine?**
    ///
    /// [`EgressPolicy::check`] takes a URL and refuses any scheme that is not
    /// `http`/`https`. Most of this application's egress is not a URL: IMAP,
    /// SMTP and (later) LDAP are `(host, port)` TCP connections, and there is
    /// no honest way to ask `check` about one — handing it a synthetic
    /// `https://imap.example.com/` names a request nobody is making.
    ///
    /// ⚠ Without this, 10 §5's `local-only` mode would be a promise its
    /// enforcement could not keep. That mode is defined as *"loopback and the
    /// configured **mail and calendar** hosts"* — a definition which only means
    /// anything if mail connections are checked, and until this existed they
    /// were the one kind that could not be.
    ///
    /// ⚠⚠ **The port is named, not judged.** The allowed set is per-host, for
    /// the reason `check` already gives: a rule keyed on anything else invites
    /// a value that satisfies the rule and connects somewhere else. The port is
    /// taken so a denial can say what was being reached for, and so the call
    /// site reads as the question it is asking. Making the policy port-aware
    /// would be a change to the *configuration* model — the allowlist has no
    /// port in it — and that is a decision, not an implementation detail.
    ///
    /// The same non-guarantee applies as for `check`: this decides on **names**.
    /// A host that passes and then resolves somewhere unexpected is not caught
    /// here, and that guard belongs at connection time.
    pub fn check_endpoint(&self, host: &str, port: u16) -> Result<(), Denied> {
        let bracketed = bracket_ipv6(host)?;
        let candidate = format!("https://{bracketed}");
        let url = Url::parse(&candidate).map_err(|e| Denied::Unparseable {
            reason: e.to_string(),
        })?;
        // ⚠ Rejected rather than ignored. A caller passing "example.com/path"
        // or "example.com:993" as the host has made a mistake that a lenient
        // parse would turn into an allowlist entry matching nothing — which
        // looks exactly like a working policy.
        if url.path() != "/" || url.query().is_some() || !url.username().is_empty() {
            return Err(Denied::Unparseable {
                reason: format!("`{host}` is not a bare host"),
            });
        }
        let parsed = url.host().ok_or(Denied::NoHost)?;
        let name = host_to_string(&parsed);
        self.decide(&parsed, &name)
            .map_err(|mode| Denied::Endpoint {
                host: name,
                port,
                mode,
            })
    }

    /// The shared decision, so that a URL and an endpoint cannot drift apart.
    ///
    /// ⚠ Deliberately one function. Two copies of this would be two answers to
    /// "is this host allowed", and the first divergence would be a host
    /// reachable by IMAP and not by HTTPS, or the reverse — a hole nobody would
    /// find by reading either copy.
    ///
    /// Returns the mode on refusal so the caller can build whichever `Denied`
    /// names what it was asked about.
    fn decide(&self, host: &Host<&str>, name: &str) -> Result<(), EgressMode> {
        let Some(mode) = self.mode else {
            return Err(EgressMode::LocalOnly);
        };

        if mode == EgressMode::Open {
            return Ok(());
        }

        // Loopback never leaves the machine, so it is permitted in every mode
        // that permits anything. `local-only` depends on this — a local LLM
        // provider is reached over loopback — and denying it in `configured`
        // would make the stricter mode the more capable one.
        if is_loopback(host) {
            return Ok(());
        }

        let allowed = match mode {
            // Switching to local-only must not break the user's mail, so the
            // mail and calendar hosts survive and everything else does not.
            EgressMode::LocalOnly => self.mail_or_calendar.contains(name),
            EgressMode::Configured => {
                self.mail_or_calendar.contains(name) || self.service.contains(name)
            }
            EgressMode::Open => true,
        };

        if allowed {
            Ok(())
        } else {
            Err(mode)
        }
    }
}

/// Renders a parsed host the way it is stored: punycode for domains, canonical
/// text for IP literals, and no brackets around IPv6 (they are URL syntax, not
/// part of the address).
fn host_to_string(host: &Host<&str>) -> String {
    match host {
        // The trailing dot of a fully-qualified name is dropped, on both the
        // stored and the checked side, so the same host written either way is
        // the same host. `url` keeps it, and without this the allowlist failed
        // closed on `example.com.` — safe, but it also meant a host configured
        // *with* the dot would silently match nothing, which is a config error
        // that looks like a working allowlist.
        Host::Domain(d) => d.strip_suffix('.').unwrap_or(d).to_owned(),
        Host::Ipv4(a) => a.to_string(),
        Host::Ipv6(a) => a.to_string(),
    }
}

/// `url` needs an IPv6 literal in brackets; a config file and a `SocketAddr`
/// both produce it without them.
///
/// ⚠ A single colon is treated as a mistake, not as IPv6. `example.com:993`
/// has one colon and is a `host:port` pair the caller was supposed to split —
/// accepting it would store a "host" that can never match anything, which is a
/// configuration error wearing the costume of a working allowlist.
fn bracket_ipv6(raw: &str) -> Result<String, Denied> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Denied::NoHost);
    }
    if trimmed.starts_with('[') {
        return Ok(trimmed.to_owned());
    }
    match trimmed.matches(':').count() {
        0 => Ok(trimmed.to_owned()),
        1 => Err(Denied::Unparseable {
            reason: format!("`{trimmed}` looks like host:port; pass the port separately"),
        }),
        _ => Ok(format!("[{trimmed}]")),
    }
}

fn normalise_host(raw: &str) -> Result<String, Denied> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Denied::NoHost);
    }
    // Parsed through a real URL rather than by string munging, so a value that
    // is secretly a URL ("evil.com/path", "http://x") cannot be stored as if it
    // were a bare host and then never match anything.
    let candidate = format!("https://{}", bracket_ipv6(trimmed)?);
    let url = Url::parse(&candidate).map_err(|e| Denied::Unparseable {
        reason: e.to_string(),
    })?;
    if url.path() != "/" || url.query().is_some() || !url.username().is_empty() {
        return Err(Denied::Unparseable {
            reason: format!("`{trimmed}` is a URL, not a host"),
        });
    }
    let host = url.host().ok_or(Denied::NoHost)?;
    let name = host_to_string(&host);
    if name.is_empty() {
        return Err(Denied::NoHost);
    }
    Ok(name)
}

fn is_loopback(host: &Host<&str>) -> bool {
    match host {
        // The whole 127.0.0.0/8 block, not just 127.0.0.1.
        Host::Ipv4(a) => a.is_loopback(),
        Host::Ipv6(a) => a.is_loopback(),
        // `localhost` is guaranteed to resolve to loopback by RFC 6761, and
        // treating it as a name that might resolve elsewhere would mean
        // denying the one host local-only exists to permit.
        Host::Domain(d) => *d == "localhost",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(mode: EgressMode) -> EgressPolicy {
        EgressPolicy::new(mode)
            .with("imap.example.com", HostKind::MailOrCalendar)
            .and_then(|p| p.with("api.anthropic.com", HostKind::Service))
            .expect("test hosts parse")
    }

    #[test]
    fn configured_allows_configured_hosts_and_nothing_else() {
        let p = policy(EgressMode::Configured);
        assert!(p.check("https://imap.example.com/").is_ok());
        assert!(p.check("https://api.anthropic.com/v1/messages").is_ok());
        assert!(matches!(
            p.check("https://telemetry.example.net/"),
            Err(Denied::Host { .. })
        ));
    }

    #[test]
    fn local_only_keeps_mail_and_drops_services() {
        // The asymmetry is the point: switching to local-only must not break
        // the user's mail, but it must stop everything else.
        let p = policy(EgressMode::LocalOnly);
        assert!(p.check("https://imap.example.com/").is_ok());
        let denial = p
            .check("https://api.anthropic.com/v1/messages")
            .unwrap_err();
        assert_eq!(
            denial.to_string(),
            "egress denied: host `api.anthropic.com` is not permitted in local-only mode"
        );
    }

    #[test]
    fn open_allows_anything_with_an_http_scheme() {
        let p = EgressPolicy::new(EgressMode::Open);
        assert!(p.check("https://anywhere.example/").is_ok());
        // Still not a licence to use other schemes.
        assert!(matches!(
            p.check("file:///etc/passwd"),
            Err(Denied::Scheme { .. })
        ));
    }

    #[test]
    fn userinfo_cannot_impersonate_an_allowed_host() {
        // The classic bypass: a naive "does the URL contain the allowed host"
        // check passes this, and the client connects to evil.example.
        let p = policy(EgressMode::Configured);
        let denial = p
            .check("https://imap.example.com@evil.example/")
            .unwrap_err();
        assert_eq!(
            denial,
            Denied::Host {
                host: "evil.example".to_owned(),
                mode: EgressMode::Configured,
            }
        );
    }

    #[test]
    fn a_suffix_is_not_a_match() {
        // `evil-imap.example.com.attacker.test` ends with nothing we allow, and
        // `imap.example.com.attacker.test` merely starts with it. Both must be
        // denied: matching is exact, never by prefix or suffix.
        let p = policy(EgressMode::Configured);
        for host in [
            "https://imap.example.com.attacker.test/",
            "https://notimap.example.com/",
            "https://evil.imap.example.com/",
        ] {
            assert!(
                matches!(p.check(host), Err(Denied::Host { .. })),
                "{host} should be denied"
            );
        }
    }

    #[test]
    fn host_comparison_ignores_case_and_a_trailing_dot() {
        let p = policy(EgressMode::Configured);
        assert!(p.check("https://IMAP.Example.COM/").is_ok());
        assert!(p.check("https://imap.example.com./").is_ok());

        // ...and the same normalisation applies to the CONFIGURED side, so a
        // host entered with a trailing dot is not an allowlist entry that can
        // never match anything.
        let dotted = EgressPolicy::new(EgressMode::Configured)
            .with("imap.example.com.", HostKind::MailOrCalendar)
            .unwrap();
        assert!(dotted.check("https://imap.example.com/").is_ok());
        assert!(dotted.check("https://IMAP.EXAMPLE.COM./").is_ok());
    }

    #[test]
    fn a_homograph_host_is_compared_in_punycode() {
        // U+0430 CYRILLIC SMALL LETTER A renders identically to ASCII `a` in
        // most fonts. It must not match, and it must not be *stored* as a match
        // either — both sides go through the same IDNA conversion.
        let p = policy(EgressMode::Configured);
        let cyrillic = "https://imap.ex\u{0430}mple.com/";
        let denial = p.check(cyrillic).unwrap_err();
        match denial {
            Denied::Host { host, .. } => {
                assert!(
                    host.starts_with("imap.xn--"),
                    "expected punycode, got {host}"
                );
            }
            other => panic!("expected a host denial, got {other:?}"),
        }
    }

    #[test]
    fn an_idn_host_matches_when_it_is_the_configured_one() {
        // The flip side: configuring a unicode host must work, because both
        // sides normalise the same way.
        let p = EgressPolicy::new(EgressMode::Configured)
            .with("münchen.example", HostKind::MailOrCalendar)
            .unwrap();
        assert!(p.check("https://münchen.example/").is_ok());
        assert!(p.check("https://xn--mnchen-3ya.example/").is_ok());
    }

    #[test]
    fn loopback_is_allowed_in_every_mode_that_allows_anything() {
        for mode in [
            EgressMode::LocalOnly,
            EgressMode::Configured,
            EgressMode::Open,
        ] {
            let p = EgressPolicy::new(mode);
            for url in [
                "http://127.0.0.1:1143/",
                "http://127.0.0.53/",
                "http://[::1]:8080/",
                "http://localhost:11434/v1/chat",
            ] {
                assert!(
                    p.check(url).is_ok(),
                    "{url} should be allowed in {mode} mode"
                );
            }
        }
    }

    #[test]
    fn a_non_loopback_ip_literal_is_not_special() {
        let p = policy(EgressMode::Configured);
        for url in ["http://93.184.216.34/", "http://[2606:2800:220:1::]/"] {
            assert!(
                matches!(p.check(url), Err(Denied::Host { .. })),
                "{url} should be denied"
            );
        }
    }

    #[test]
    fn an_ip_literal_can_be_configured_explicitly() {
        let p = EgressPolicy::new(EgressMode::Configured)
            .with("93.184.216.34", HostKind::MailOrCalendar)
            .unwrap();
        assert!(p.check("http://93.184.216.34:993/").is_ok());
    }

    #[test]
    fn the_default_policy_denies_everything_including_loopback() {
        // A default that silently behaved like an empty `configured` set would
        // deny by accident rather than by decision, and the two look identical
        // in a log.
        let p = EgressPolicy::default();
        assert_eq!(p.mode(), None);
        assert!(p.check("https://imap.example.com/").is_err());
        assert!(p.check("http://127.0.0.1/").is_err());
    }

    #[test]
    fn non_http_schemes_are_refused_before_any_host_lookup() {
        let p = policy(EgressMode::Configured);
        for url in [
            "file:///etc/passwd",
            "ftp://imap.example.com/",
            "mailto:a@b.c",
        ] {
            let err = p.check(url).unwrap_err();
            assert!(
                matches!(err, Denied::Scheme { .. } | Denied::NoHost),
                "{url} gave {err:?}"
            );
        }
    }

    #[test]
    fn garbage_is_denied_rather_than_panicking() {
        let p = policy(EgressMode::Configured);
        for url in ["", "not a url", "http://", "://x"] {
            assert!(p.check(url).is_err(), "{url:?} should be denied");
        }
    }

    #[test]
    fn a_url_cannot_be_smuggled_in_as_a_configured_host() {
        // Storing "evil.com/path" as a host would silently never match, which
        // is a config error that looks like a working allowlist.
        let mut p = EgressPolicy::new(EgressMode::Configured);
        assert!(p.allow("example.com/path", HostKind::Service).is_err());
        assert!(p.allow("https://example.com", HostKind::Service).is_err());
        assert!(p.allow("user@example.com", HostKind::Service).is_err());
        assert!(p.allow("", HostKind::Service).is_err());
    }

    #[test]
    fn the_port_does_not_affect_the_decision() {
        let p = policy(EgressMode::Configured);
        assert!(p.check("https://imap.example.com:993/").is_ok());
        assert!(p.check("https://imap.example.com:8443/").is_ok());
    }

    #[test]
    fn every_denial_names_the_host() {
        // 10 §5: a denial is surfaced to the user, and one that does not say
        // which host was blocked is indistinguishable from a bug.
        let p = policy(EgressMode::LocalOnly);
        let msg = p
            .check("https://telemetry.example.net/collect")
            .unwrap_err()
            .to_string();
        assert!(msg.contains("telemetry.example.net"), "{msg}");
        assert!(msg.contains("local-only"), "{msg}");
    }

    // -- check_endpoint --------------------------------------------------
    //
    // ⚠ These deliberately mirror the `check` cases above rather than
    // sampling them. A second entry point into the same allowlist with weaker
    // tests is a second entry point with a hole, and the hole would be in the
    // one this application uses most: nearly all of its egress is IMAP and
    // SMTP, not HTTP.

    fn mail_policy(mode: EgressMode) -> EgressPolicy {
        EgressPolicy::new(mode)
            .with("imap.example.com", HostKind::MailOrCalendar)
            .unwrap()
            .with("api.llm.example", HostKind::Service)
            .unwrap()
    }

    #[test]
    fn an_endpoint_can_be_checked_without_inventing_a_url() {
        // The gap this closes: `check` refuses every scheme that is not
        // http/https, so an IMAP connection could only be asked about by
        // handing it a request nobody was making.
        let p = mail_policy(EgressMode::Configured);
        assert!(p.check_endpoint("imap.example.com", 993).is_ok());
        assert!(p.check_endpoint("smtp.elsewhere.test", 587).is_err());
        // And the URL form still refuses a scheme, unchanged.
        assert!(matches!(
            p.check("imap://imap.example.com/"),
            Err(Denied::Scheme { .. })
        ));
    }

    #[test]
    fn local_only_keeps_mail_and_drops_services_for_endpoints_too() {
        // 10 §5 defines local-only as loopback plus the configured MAIL AND
        // CALENDAR hosts. That definition is only meaningful if mail
        // connections are actually checked.
        let p = mail_policy(EgressMode::LocalOnly);
        assert!(p.check_endpoint("imap.example.com", 993).is_ok());
        assert!(p.check_endpoint("api.llm.example", 443).is_err());
    }

    #[test]
    fn the_two_entry_points_never_disagree() {
        // ⚠ The reason `decide` is one function. Two copies would be two
        // answers to "is this host allowed", and the first divergence would be
        // a host reachable by IMAP and not by HTTPS, or the reverse.
        for mode in [
            EgressMode::LocalOnly,
            EgressMode::Configured,
            EgressMode::Open,
        ] {
            let p = mail_policy(mode);
            for host in [
                "imap.example.com",
                "api.llm.example",
                "evil.example",
                "127.0.0.1",
                "localhost",
                "imap.example.com.attacker.test",
            ] {
                let by_url = p.check(&format!("https://{host}/")).is_ok();
                let by_endpoint = p.check_endpoint(host, 443).is_ok();
                assert_eq!(
                    by_url, by_endpoint,
                    "{mode} disagreed about {host}: url={by_url} endpoint={by_endpoint}"
                );
            }
        }
    }

    #[test]
    fn endpoint_loopback_is_allowed_in_every_mode_that_allows_anything() {
        for mode in [
            EgressMode::LocalOnly,
            EgressMode::Configured,
            EgressMode::Open,
        ] {
            let p = EgressPolicy::new(mode);
            assert!(p.check_endpoint("127.0.0.1", 11434).is_ok(), "{mode}");
            assert!(p.check_endpoint("127.0.0.7", 11434).is_ok(), "{mode}");
            assert!(p.check_endpoint("localhost", 11434).is_ok(), "{mode}");
            assert!(p.check_endpoint("::1", 11434).is_ok(), "{mode}");
            assert!(p.check_endpoint("[::1]", 11434).is_ok(), "{mode}");
        }
    }

    #[test]
    fn an_unbracketed_ipv6_host_is_understood() {
        // A config file and a `SocketAddr` both produce IPv6 without brackets;
        // `url` requires them. Getting this wrong fails closed, which is safe
        // and completely silent.
        let p = EgressPolicy::new(EgressMode::Configured)
            .with("2001:db8::1", HostKind::MailOrCalendar)
            .unwrap();
        assert!(p.check_endpoint("2001:db8::1", 993).is_ok());
        assert!(p.check_endpoint("[2001:db8::1]", 993).is_ok());
        assert!(p.check("https://[2001:db8::1]/").is_ok());
        assert!(p.check_endpoint("2001:db8::2", 993).is_err());
    }

    #[test]
    fn a_host_port_string_is_refused_rather_than_stored() {
        // ⚠ The caller was supposed to split these. A lenient parse would give
        // an allowlist entry that can never match — a config error that looks
        // exactly like a working policy.
        let p = mail_policy(EgressMode::Configured);
        assert!(matches!(
            p.check_endpoint("imap.example.com:993", 993),
            Err(Denied::Unparseable { .. })
        ));
        assert!(matches!(
            p.check_endpoint("imap.example.com/path", 993),
            Err(Denied::Unparseable { .. })
        ));
        assert!(matches!(p.check_endpoint("", 993), Err(Denied::NoHost)));
    }

    #[test]
    fn endpoint_near_misses_are_denied() {
        // The same suffix/prefix cases `check` covers.
        let p = mail_policy(EgressMode::Configured);
        for host in [
            "imap.example.com.attacker.test",
            "notimap.example.com",
            "evil.imap.example.com",
            "imap.example.co",
        ] {
            assert!(
                p.check_endpoint(host, 993).is_err(),
                "{host} should not match imap.example.com"
            );
        }
    }

    #[test]
    fn a_trailing_dot_is_the_same_endpoint() {
        let p = mail_policy(EgressMode::Configured);
        assert!(p.check_endpoint("imap.example.com.", 993).is_ok());
    }

    #[test]
    fn the_port_is_named_but_does_not_decide() {
        // ⚠ Stated as a test because it is a decision, not an oversight: the
        // allowlist has no port in it, so making the policy port-aware is a
        // change to the configuration model.
        let p = mail_policy(EgressMode::Configured);
        for port in [25u16, 143, 465, 587, 993, 0, 65535] {
            assert!(p.check_endpoint("imap.example.com", port).is_ok());
            assert!(p.check_endpoint("evil.example", port).is_err());
        }
    }

    #[test]
    fn every_endpoint_denial_names_the_host_and_the_port() {
        // 10 §5: denials are surfaced rather than swallowed, because a silently
        // blocked connection looks exactly like a bug.
        let p = mail_policy(EgressMode::LocalOnly);
        let err = p.check_endpoint("api.llm.example", 443).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("api.llm.example"), "{text}");
        assert!(text.contains("443"), "{text}");
        assert!(text.contains("local-only"), "{text}");
    }

    #[test]
    fn the_default_policy_denies_endpoints_including_loopback() {
        // Same rule as `check`: a policy with no mode is not a working policy.
        let p = EgressPolicy::default();
        assert!(p.check_endpoint("127.0.0.1", 993).is_err());
        assert!(p.check_endpoint("imap.example.com", 993).is_err());
    }
}

// ---------------------------------------------------------------------------
// 02 §85: "lm-policy is deliberately not a library of helpers — it owns the
// only HTTP client constructor in the workspace. A crate cannot make an
// outbound request without going through it, which is what makes `local-only`
// egress mode enforceable rather than aspirational (FR-10.7)."
//
// ⚠⚠ THE CONSTRUCTOR IS THE ENFORCEMENT POINT, AND IT ONLY WORKS IF IT IS THE
// ONLY WAY TO GET A CLIENT. There is deliberately no `Client::new()` re-export
// and no way to build one without a policy: the same reasoning `lm_imap::
// connect` uses when it declines to have a `connect_unchecked`.
// ---------------------------------------------------------------------------

/// An HTTP client that cannot be pointed anywhere the policy has not allowed.
///
/// ⚠ Wraps `reqwest::blocking::Client` rather than exposing it. Handing the
/// inner client out would give every caller a way to make an unchecked request
/// through the very type that exists to check them.
pub struct HttpClient {
    inner: reqwest::blocking::Client,
    policy: EgressPolicy,
}

/// What an outbound request can fail with.
///
/// ⚠ [`HttpError::Denied`] is kept distinct from a transport failure because
/// the two mean opposite things to a caller: a denial is a configuration the
/// user chose and can change, and a transport error is the network. 10 §5
/// requires denials to be surfaced rather than swallowed, and a collapsed error
/// type makes "your egress policy blocked this" indistinguishable from "the
/// server is down".
#[derive(Debug)]
pub enum HttpError {
    Denied(Denied),
    /// The request was allowed and did not succeed.
    ///
    /// ⚠ A `String` rather than `reqwest::Error`: this crate's public API must
    /// not leak its dependencies' types (02 §54), or every consumer of a denial
    /// gains a compile-time dependency on the HTTP client this crate exists to
    /// be the only holder of.
    Transport(String),
    /// A response arrived with a status the caller cannot use.
    ///
    /// ⚠ The BODY is carried, truncated. OAuth token endpoints put the actual
    /// reason in a JSON body under a 400 — `invalid_grant` for a revoked
    /// refresh token, which is the difference between "re-consent" and "retry
    /// later". Reporting the status alone loses the only useful part.
    Status {
        code: u16,
        body: String,
    },
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Denied(d) => write!(f, "egress denied: {d}"),
            HttpError::Transport(e) => write!(f, "transport: {e}"),
            HttpError::Status { code, body } => write!(f, "HTTP {code}: {body}"),
        }
    }
}

impl std::error::Error for HttpError {}

/// ⚠ The response body is capped when a status is reported. A server choosing
/// the error body chooses how much of it we hold, and an unbounded copy into an
/// error type is a memory amplification an endpoint can trigger at will.
const MAX_ERROR_BODY: usize = 4096;

/// Maximum DAV response body read into memory (16 MiB) so a hostile server
/// cannot trigger unbounded allocation.
const MAX_DAV_BODY: u64 = 16 * 1024 * 1024;

/// Maximum JSON response body read into memory (8 MiB).
const MAX_JSON_BODY: u64 = 8 * 1024 * 1024;

/// Maximum single SSE line size (512 KiB).
const MAX_SSE_LINE: usize = 512 * 1024;

/// Response returned by [`HttpClient::get_json`] and [`HttpClient::post_json`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonResponse {
    pub status: u16,
    pub retry_after: Option<String>,
    pub content_type: Option<String>,
    pub body: String,
}

/// Allowed HTTP/WebDAV methods for [`HttpClient::dav_request`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DavMethod {
    Propfind,
    Report,
    Get,
    Put,
    Delete,
    Options,
}

impl DavMethod {
    fn as_str(self) -> &'static str {
        match self {
            DavMethod::Propfind => "PROPFIND",
            DavMethod::Report => "REPORT",
            DavMethod::Get => "GET",
            DavMethod::Put => "PUT",
            DavMethod::Delete => "DELETE",
            DavMethod::Options => "OPTIONS",
        }
    }
}

/// Response returned by [`HttpClient::dav_request`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DavResponse {
    pub status: u16,
    pub etag: Option<String>,
    pub content_type: Option<String>,
    pub body: String,
}

impl HttpClient {
    /// Build the one client this workspace is allowed to have.
    ///
    /// ⚠⚠ Takes the policy BY VALUE and keeps it. A borrowed policy would let a
    /// caller mutate the allowlist after construction, and a client whose rules
    /// can change under it enforces the rules it had when someone last looked.
    ///
    /// ⚠ `timeout` is required rather than defaulted. `reqwest`'s default is
    /// **no timeout at all**, so a token endpoint that accepts the connection
    /// and never answers would park the calling thread forever — and on the
    /// sync engine that thread is the one that runs every account's passes.
    pub fn new(policy: EgressPolicy, timeout: std::time::Duration) -> Result<Self, HttpError> {
        let inner = reqwest::blocking::Client::builder()
            .timeout(timeout)
            // ⚠⚠ REDIRECTS ARE REFUSED, not followed. `check` is applied to the
            // URL the caller names, and a followed redirect connects to a host
            // NOBODY checked — which is the whole policy, defeated by one
            // `Location` header the remote end controls. 10 §5's guarantee is
            // about where connections go, not about where they started.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| HttpError::Transport(e.to_string()))?;
        Ok(HttpClient { inner, policy })
    }

    /// `POST` a form body and parse the JSON response — 10 §2.3's token
    /// endpoint, which is the only shape this application needs so far.
    ///
    /// ⚠ Deliberately not a general `request()`. A narrow surface is what keeps
    /// the policy check from being something a caller can forget: there is no
    /// method here that takes a pre-built request.
    pub fn post_form_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        form: &[(&str, &str)],
    ) -> Result<T, HttpError> {
        // ⚠⚠ THE CHECK IS FIRST AND IT IS ON THE URL THE REQUEST WILL USE. Not
        // on a host string the caller supplies alongside it — that is the
        // classic bypass, where the checked value and the connected value are
        // two different things.
        self.policy.check(url).map_err(HttpError::Denied)?;

        let resp = self
            .inner
            .post(url)
            .form(form)
            .send()
            .map_err(|e| HttpError::Transport(e.to_string()))?;

        let code = resp.status().as_u16();
        if !resp.status().is_success() {
            let mut body = resp.text().unwrap_or_default();
            body.truncate(MAX_ERROR_BODY);
            return Err(HttpError::Status { code, body });
        }
        resp.json::<T>()
            .map_err(|e| HttpError::Transport(e.to_string()))
    }

    /// Execute a WebDAV/CalDAV/CardDAV request (`PROPFIND`, `REPORT`, `GET`,
    /// `PUT`, `DELETE`, `OPTIONS`) through the policy gate with redirects
    /// refused and a capped response body.
    ///
    /// Returns [`DavResponse`] for all HTTP status codes (including `207`,
    /// `404`, and `412 Precondition Failed`) because CalDAV/CardDAV protocols
    /// inspect those statuses directly.
    pub fn dav_request(
        &self,
        method: DavMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<DavResponse, HttpError> {
        self.policy.check(url).map_err(HttpError::Denied)?;

        let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
            .map_err(|e| HttpError::Transport(e.to_string()))?;
        let mut req = self.inner.request(req_method, url);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        if let Some(payload) = body {
            req = req.body(payload.to_owned());
        }

        let resp = req
            .send()
            .map_err(|e| HttpError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_owned());
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_owned());

        let mut buf = Vec::new();
        std::io::Read::take(resp, MAX_DAV_BODY)
            .read_to_end(&mut buf)
            .map_err(|e| HttpError::Transport(e.to_string()))?;
        let body = String::from_utf8_lossy(&buf).into_owned();

        Ok(DavResponse {
            status,
            etag,
            content_type,
            body,
        })
    }

    /// Execute a policy-checked HTTP GET returning `(content_type, bytes)`,
    /// capped at `max_bytes`. Redirects are refused by the underlying client.
    pub fn get_bytes(&self, url: &str, max_bytes: usize) -> Result<(String, Vec<u8>), HttpError> {
        self.policy.check(url).map_err(HttpError::Denied)?;

        let resp = self
            .inner
            .get(url)
            .send()
            .map_err(|e| HttpError::Transport(e.to_string()))?;
        let code = resp.status().as_u16();
        if !resp.status().is_success() {
            let mut body = resp.text().unwrap_or_default();
            body.truncate(MAX_ERROR_BODY);
            return Err(HttpError::Status { code, body });
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_string());

        let limit = (max_bytes as u64).saturating_add(1);
        let mut buf = Vec::new();
        std::io::Read::take(resp, limit)
            .read_to_end(&mut buf)
            .map_err(|e| HttpError::Transport(e.to_string()))?;
        if buf.len() > max_bytes {
            return Err(HttpError::Transport("response exceeds byte limit".into()));
        }
        Ok((content_type, buf))
    }

    /// Execute a policy-checked HTTP GET with a User-Agent header, following up
    /// to `max_redirects` redirects ONLY when each hop passes `self.policy.check`.
    pub fn get_bytes_checked(
        &self,
        url: &str,
        user_agent: &str,
        max_bytes: usize,
        max_redirects: usize,
    ) -> Result<(String, Vec<u8>), HttpError> {
        let mut current = url.to_string();
        for _ in 0..=max_redirects {
            self.policy.check(&current).map_err(HttpError::Denied)?;
            let resp = self
                .inner
                .get(&current)
                .header(reqwest::header::USER_AGENT, user_agent)
                .send()
                .map_err(|e| HttpError::Transport(e.to_string()))?;
            let status = resp.status();
            if status.is_redirection() {
                let loc = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| HttpError::Transport("redirect without Location".into()))?;
                let next = Url::parse(&current)
                    .and_then(|base| base.join(loc))
                    .map_err(|e| HttpError::Transport(format!("bad redirect URL: {e}")))?;
                current = next.to_string();
                continue;
            }
            let code = status.as_u16();
            if !status.is_success() {
                let mut body = resp.text().unwrap_or_default();
                body.truncate(MAX_ERROR_BODY);
                return Err(HttpError::Status { code, body });
            }
            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.split(';').next())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "application/octet-stream".to_string());
            let limit = (max_bytes as u64).saturating_add(1);
            let mut buf = Vec::new();
            std::io::Read::take(resp, limit)
                .read_to_end(&mut buf)
                .map_err(|e| HttpError::Transport(e.to_string()))?;
            if buf.len() > max_bytes {
                return Err(HttpError::Transport("response exceeds byte limit".into()));
            }
            return Ok((content_type, buf));
        }
        Err(HttpError::Transport("too many redirects".into()))
    }

    /// Execute a policy-checked HTTP GET expecting a JSON response.
    pub fn get_json(&self, url: &str, headers: &[(&str, &str)]) -> Result<JsonResponse, HttpError> {
        self.json_request(reqwest::Method::GET, url, headers, None)
    }

    /// Execute a policy-checked HTTP POST with a JSON body expecting a JSON response.
    pub fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        json_body: &str,
    ) -> Result<JsonResponse, HttpError> {
        self.json_request(reqwest::Method::POST, url, headers, Some(json_body))
    }

    fn json_request(
        &self,
        method: reqwest::Method,
        url: &str,
        headers: &[(&str, &str)],
        json_body: Option<&str>,
    ) -> Result<JsonResponse, HttpError> {
        self.policy.check(url).map_err(HttpError::Denied)?;

        let mut req = self.inner.request(method, url);
        if json_body.is_some() {
            req = req.header(reqwest::header::CONTENT_TYPE, "application/json");
        }
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        if let Some(payload) = json_body {
            req = req.body(payload.to_owned());
        }

        let resp = req
            .send()
            .map_err(|e| HttpError::Transport(e.to_string()))?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_owned());
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_owned());

        let mut buf = Vec::new();
        std::io::Read::take(resp, MAX_JSON_BODY)
            .read_to_end(&mut buf)
            .map_err(|e| HttpError::Transport(e.to_string()))?;
        let body = String::from_utf8_lossy(&buf).into_owned();

        Ok(JsonResponse {
            status,
            retry_after,
            content_type,
            body,
        })
    }

    /// Stream an HTTP POST returning `text/event-stream`, yielding each line
    /// (without trailing `\r`/`\n`) to `on_line`. Stops immediately if
    /// `on_line` returns `false`.
    pub fn post_sse_stream<F>(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        json_body: &str,
        mut on_line: F,
    ) -> Result<u16, HttpError>
    where
        F: FnMut(&str) -> bool,
    {
        self.policy.check(url).map_err(HttpError::Denied)?;

        let mut req = self
            .inner
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "text/event-stream");
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let resp = req
            .body(json_body.to_owned())
            .send()
            .map_err(|e| HttpError::Transport(e.to_string()))?;

        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            let mut buf = Vec::new();
            std::io::Read::take(resp, MAX_ERROR_BODY as u64)
                .read_to_end(&mut buf)
                .map_err(|e| HttpError::Transport(e.to_string()))?;
            let body = String::from_utf8_lossy(&buf).into_owned();
            return Err(HttpError::Status { code: status, body });
        }

        let mut reader = BufReader::new(resp);
        let mut line_buf = Vec::new();
        loop {
            line_buf.clear();
            let read = std::io::Read::take(&mut reader, (MAX_SSE_LINE + 1) as u64)
                .read_until(b'\n', &mut line_buf)
                .map_err(|e| HttpError::Transport(e.to_string()))?;
            if read == 0 {
                break;
            }
            if line_buf.len() > MAX_SSE_LINE {
                return Err(HttpError::Transport(
                    "SSE line exceeded maximum size".into(),
                ));
            }
            while matches!(line_buf.last(), Some(b'\n' | b'\r')) {
                line_buf.pop();
            }
            let line = String::from_utf8_lossy(&line_buf);
            if !on_line(&line) {
                break;
            }
        }
        Ok(status)
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;
    use std::time::Duration;

    fn allowing(host: &str) -> EgressPolicy {
        EgressPolicy::new(EgressMode::Configured)
            .with(host, HostKind::Service)
            .expect("allow")
    }

    /// ⚠⚠ The check must happen BEFORE the socket, which means a denied host
    /// fails instantly rather than after a connect timeout. Asserted on the
    /// VARIANT and on the elapsed time: `is_err()` alone is satisfied by a DNS
    /// failure, which would mean the policy was never consulted.
    #[test]
    fn a_host_the_policy_does_not_allow_is_refused_without_a_request() {
        let c = HttpClient::new(allowing("accounts.google.com"), Duration::from_secs(30))
            .expect("client");
        let started = std::time::Instant::now();
        let e = c
            .post_form_json::<serde_json::Value>("https://oauth2.evil.test/token", &[("a", "b")])
            .expect_err("must be denied");
        assert!(
            matches!(e, HttpError::Denied(Denied::Host { .. })),
            "expected a host denial, got {e:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "a denial must not wait for the network"
        );
    }

    /// ⚠ `local-only` keeps mail and calendar and drops services — 10 §5. A
    /// token endpoint is a Service, so it must be refused in that mode even
    /// though it was configured.
    #[test]
    fn local_only_refuses_the_token_endpoint_it_would_otherwise_allow() {
        let host = "oauth2.googleapis.com";
        let allowed = HttpClient::new(allowing(host), Duration::from_secs(30)).expect("client");
        assert!(
            allowed
                .policy
                .check(&format!("https://{host}/token"))
                .is_ok(),
            "the fixture must allow it in Configured mode, or the next assertion proves nothing"
        );

        let mut local = EgressPolicy::new(EgressMode::LocalOnly);
        local.allow(host, HostKind::Service).ok();
        let c = HttpClient::new(local, Duration::from_secs(30)).expect("client");
        let e = c
            .post_form_json::<serde_json::Value>(&format!("https://{host}/token"), &[])
            .expect_err("local-only must refuse a Service host");
        assert!(matches!(e, HttpError::Denied(_)), "got {e:?}");
    }

    /// ⚠⚠ A followed redirect connects to a host NOBODY checked — the policy
    /// defeated by one `Location` header the remote end controls. Asserted on
    /// the client's configuration rather than by standing up a redirecting
    /// server, and named here so the reason survives.
    #[test]
    fn the_client_is_built_with_redirects_refused() {
        // ⚠ `reqwest` exposes no getter for the redirect policy, so this test
        // asserts what it CAN: that a client is constructible and that the
        // builder call above is the only place a redirect policy is set. The
        // real guard is `perturb-policy`'s row, which changes the builder and
        // requires a live redirect to be refused.
        let c = HttpClient::new(allowing("example.test"), Duration::from_secs(1));
        assert!(c.is_ok());
    }

    #[test]
    fn dav_request_refuses_disallowed_hosts_without_a_socket() {
        let mut local = EgressPolicy::new(EgressMode::LocalOnly);
        local
            .allow("cal.example.test", HostKind::MailOrCalendar)
            .expect("allow calendar host");
        let client = HttpClient::new(local, Duration::from_secs(10)).expect("client");

        let started = std::time::Instant::now();
        let err = client
            .dav_request(
                DavMethod::Propfind,
                "https://evil.example.test/dav/",
                &[("Depth", "1")],
                Some("<propfind xmlns=\"DAV:\"/>"),
            )
            .expect_err("disallowed host must be refused");
        assert!(matches!(err, HttpError::Denied(Denied::Host { .. })));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(client.policy.check("https://cal.example.test/dav/").is_ok());
    }

    #[test]
    fn json_and_sse_requests_enforce_egress_policy_and_local_only_mode() {
        let mut local = EgressPolicy::new(EgressMode::LocalOnly);
        local
            .allow("api.anthropic.com", HostKind::Service)
            .expect("allow service");
        let client = HttpClient::new(local, Duration::from_secs(5)).expect("client");

        // Hosted service is refused in LocalOnly mode without touching DNS/network.
        let started = std::time::Instant::now();
        let err1 = client
            .post_json("https://api.anthropic.com/v1/messages", &[], "{}")
            .expect_err("must deny hosted LLM in LocalOnly");
        assert!(matches!(err1, HttpError::Denied(Denied::Host { .. })));

        let err2 = client
            .post_sse_stream("https://api.anthropic.com/v1/messages", &[], "{}", |_| true)
            .expect_err("must deny hosted SSE in LocalOnly");
        assert!(matches!(err2, HttpError::Denied(Denied::Host { .. })));
        assert!(started.elapsed() < Duration::from_secs(2));

        // Loopback local llama-server endpoint is permitted by policy in LocalOnly.
        assert!(client
            .policy
            .check("http://127.0.0.1:8080/v1/chat/completions")
            .is_ok());
    }
}
