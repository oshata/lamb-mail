import { useEffect, useState } from "react";
import { callHost, underTauri } from "../lib/host";
import type { Suggestion } from "../ipc/Suggestion";
import type { SetupOutcome } from "../ipc/SetupOutcome";

/**
 * # ⚠⚠ ONE add-account form, rendered in TWO places
 *
 * This was 03 §14 screen 1, inline in `Onboarding.tsx`, until 03 §11's Accounts
 * pane needed the same thing. It is extracted rather than copied on purpose:
 * everything below that reads like fussy detail — the `touched` map, the
 * backend-decides-OAuth rule, the iCloud app-specific-password note, the
 * `failed` prefix that was wrong for a year — is a bug that reached a screen
 * once already. **A second copy is a second place for each of them to come
 * back, in the surface that gets looked at less.**
 *
 * ⚠ The two callers differ only in `idPrefix`. If a third difference ever
 * appears, it belongs in a prop rather than in a fork.
 */
interface Props {
  /** Called once an account has actually been created. */
  readonly onAdded: () => void;
  /**
   * Prefix for the field ids, so two mounts cannot collide.
   *
   * ⚠ Defaults to `ob`, which is what Onboarding's DOM already had — the
   * extraction is meant to be invisible to anything looking at that screen.
   */
  readonly idPrefix?: string;
}

/**
 * Screen 1 — 03 §14: *"one email field, autoconfiguration, OAuth in a system
 * browser window. Manual entry behind 'Set up manually'."*
 *
 * ⚠⚠ **THIS COMMENT SAID OAUTH WAS NOT OFFERED UNTIL 2026-08-20**, on the
 * reasoning that "there is no `AUTHENTICATE XOAUTH2` in `lm-imap`, so a Google
 * or Microsoft button would open a browser, complete a flow, and then fail to
 * sign in". That reasoning was right and its premise is gone: XOAUTH2, the
 * PKCE flow, the token exchange and the refresh all landed the same day.
 *
 * ⚠ The button is shown only when `suggestion.oauth` is set, which the BACKEND
 * answers from `lm_oauth::providers`' fixed whole-host table — the same table
 * the sign-in and refresh paths use. Deciding it here from the address domain
 * would let the UI and the backend disagree about which accounts are OAuth.
 *
 * ⚠ And the password field is HIDDEN for those accounts rather than merely
 * ignored: Gmail and Outlook.com accept neither a password nor an app-specific
 * one over IMAP, so a field beside the button is a field that cannot work.
 */
/**
 * The conventional port for a transport — `Security::default_port`'s two
 * numbers.
 *
 * ⚠ DUPLICATED FROM RUST, knowingly. It is offered the instant the picker
 * moves, before any request, and a round trip to the host for two constants
 * would put a spinner on a radio button. ⚠ Nothing asserts the two copies
 * agree, so if `default_port` ever changes, this is the second place.
 */
const defaultPort = (sec: string) => (sec === "start_tls" ? "143" : "993");
const defaultSmtpPort = (sec: string) => (sec === "start_tls" ? "587" : "465");

export function AddAccount({ onAdded, idPrefix = "ob" }: Props) {
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [suggestion, setSuggestion] = useState<Suggestion | undefined>();
  const [manual, setManual] = useState(false);
  const [host, setHost] = useState("");
  const [port, setPort] = useState("993");
  const [username, setUsername] = useState("");
  // ⚠ `implicit_tls` | `start_tls` — the tags `Security::tag` produces. Both
  // require TLS; neither is cleartext. See the note by the picker below.
  const [security, setSecurity] = useState("implicit_tls");
  const [smtpHost, setSmtpHost] = useState("");
  const [smtpPort, setSmtpPort] = useState("465");
  const [smtpUsername, setSmtpUsername] = useState("");
  const [smtpSecurity, setSmtpSecurity] = useState("implicit_tls");
  // ⚠⚠ WHICH FIELDS THE USER HAS ACTUALLY EDITED. An emptiness test cannot
  // tell "the user has typed nothing" from "we auto-filled a partial
  // suggestion a keystroke ago", and that difference is the whole bug this
  // replaced: typing `johnappleseed@icloud.com` one character at a time makes
  // `suggest_account` fire on `johnappleseed@` and `johnappleseed@i` first, so
  // the manual form latched `imap.i` and `johnappleseed@` and never corrected
  // them once the fields stopped being empty.
  // ❗ Found on the viewport rig. tsc was clean and the nine-image matrix was
  // 74/74 — the DOM was right and the values were nonsense.
  const [touched, setTouched] = useState<Record<string, boolean>>({});
  const edit = (k: string, set: (v: string) => void) => (v: string) => {
    setTouched((t) => ({ ...t, [k]: true }));
    set(v);
  };
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<SetupOutcome | undefined>();
  // ⚠ The backend's answer, never a local guess — see the note above.
  const oauth = !manual && (suggestion?.oauth ?? false);

  // ⚠ On every keystroke, and that is safe: `suggest_account` is pure and
  // touches no network, so nothing leaves the machine while an address is
  // still half-typed. It also never fails — a half-typed address returns the
  // manual tier rather than an error.
  useEffect(() => {
    let live = true;
    if (!email.includes("@")) {
      setSuggestion(undefined);
      return;
    }
    void callHost<Suggestion>("suggest_account", { email }).then((s) => {
      if (!live || !s) return;
      setSuggestion(s);
      // ⚠ Mirrors the LATEST suggestion into every field the user has not
      // edited, rather than only into empty ones — so a partial suggestion
      // from a half-typed address is replaced as the address is completed
      // instead of latching. Overwriting a field the user HAS edited is the
      // other failure, and `touched` is what separates the two.
      if (!touched.host) setHost(s.host);
      if (!touched.username) setUsername(s.username);
      // ⚠ The backend's resolved transport, not a local guess — the same rule
      // the `oauth` flag follows, and for the same reason. `suggest_account`
      // now reports what `lookup` actually resolved instead of a hardcoded
      // literal, so this can be trusted where it could not have been before.
      if (!touched.security) setSecurity(s.security);
      // ⚠⚠ THE PORT FOLLOWS WHICHEVER OF THE TWO THE USER CHOSE THEMSELVES.
      // This line was `setPort(String(s.port))`, which was right while there
      // was no picker and WRONG the moment there was one: a deliberate 143
      // would be reset to 993 on the very next keystroke in the address field.
      // That is the latching bug the `touched` map exists to prevent, running
      // in the other direction — and it would have looked like "the port box
      // keeps changing by itself".
      if (!touched.port) {
        setPort(touched.security ? defaultPort(security) : String(s.port));
      }
      if (!touched.smtpHost) setSmtpHost(s.smtpHost);
      if (!touched.smtpUsername) setSmtpUsername(s.smtpUsername);
      if (!touched.smtpSecurity) setSmtpSecurity(s.smtpSecurity);
      if (!touched.smtpPort) {
        setSmtpPort(touched.smtpSecurity ? defaultSmtpPort(smtpSecurity) : String(s.smtpPort));
      }
    });
    return () => {
      live = false;
    };
  }, [
    email,
    touched.host,
    touched.username,
    touched.port,
    touched.security,
    security,
    touched.smtpHost,
    touched.smtpUsername,
    touched.smtpPort,
    touched.smtpSecurity,
    smtpSecurity,
  ]);

  /**
   * ⚠ Picking a transport moves the port WITH it, but only while the user has
   * not typed one. Someone who chooses STARTTLS and is left on 993 gets a
   * connection that cannot complete and nothing on screen saying why.
   */
  const chooseSecurity = (v: string) => {
    setTouched((t) => ({ ...t, security: true }));
    setSecurity(v);
    if (!touched.port) setPort(defaultPort(v));
  };

  const chooseSmtpSecurity = (v: string) => {
    setTouched((t) => ({ ...t, smtpSecurity: true }));
    setSmtpSecurity(v);
    if (!touched.smtpPort) setSmtpPort(defaultSmtpPort(v));
  };

  /**
   * 03 §14: *"OAuth in a system browser window."*
   *
   * ⚠⚠ The browser is opened by the HOST, not by this webview. 10 §2.3 forbids
   * an embedded webview for consent — it defeats the user's ability to verify
   * the origin and their password manager's ability to check it — and this
   * whole UI is a webview, so the temptation is real.
   * ⚠ This call blocks for as long as the user takes, up to the host's own
   * three-minute limit. The button stays disabled and says what is happening,
   * because a UI that looks idle while a browser is open reads as a click that
   * did nothing.
   */
  const signInWithProvider = async () => {
    setBusy(true);
    setOutcome(undefined);
    const res = await callHost<SetupOutcome>("start_oauth", {
      request: {
        email,
        host: suggestion?.host ?? host,
        port: Number(suggestion?.port ?? port),
        username: suggestion?.username ?? username,
        displayName: null,
        mailbox: null,
        // ⚠ Always the SUGGESTION's, never the picker's. This button only
        // exists when `!manual`, so the picker is not on screen — and the host
        // refuses anything but implicit TLS on an OAuth sign-in anyway, since
        // neither provider in its fixed table offers STARTTLS.
        security: suggestion?.security ?? "implicit_tls",
        smtpHost: (suggestion?.smtpHost ?? smtpHost) || null,
        smtpPort: suggestion?.smtpPort ?? (smtpPort.trim() ? Number(smtpPort) : null),
        smtpUsername: (suggestion?.smtpUsername ?? smtpUsername) || null,
        smtpSecurity: suggestion?.smtpSecurity ?? smtpSecurity,
      },
    });
    setBusy(false);
    if (!res) {
      setOutcome({ kind: "failed", detail: "the host is not available" } as SetupOutcome);
      return;
    }
    setOutcome(res);
    if (res.kind === "created") onAdded();
  };

  const submit = async () => {
    setBusy(true);
    setOutcome(undefined);
    const activeSmtpHost = (manual ? smtpHost : (suggestion?.smtpHost ?? smtpHost)).trim();
    const activeSmtpPort = manual ? smtpPort : String(suggestion?.smtpPort ?? smtpPort);
    const activeSmtpUser = (manual ? smtpUsername : (suggestion?.smtpUsername ?? smtpUsername)).trim();
    const res = await callHost<SetupOutcome>("create_account", {
      request: {
        email,
        host: manual ? host : (suggestion?.host ?? host),
        port: Number(manual ? port : (suggestion?.port ?? port)),
        username: manual ? username : (suggestion?.username ?? username),
        displayName: null,
        mailbox: null,
        // ⚠ Required by `SetupRequest`, deliberately not optional: the host
        // refuses a missing or unrecognised value rather than assuming one.
        security: manual ? security : (suggestion?.security ?? security),
        smtpHost: activeSmtpHost || null,
        smtpPort: activeSmtpHost && activeSmtpPort.trim() ? Number(activeSmtpPort) : null,
        smtpUsername: activeSmtpHost && activeSmtpUser ? activeSmtpUser : null,
        smtpSecurity: activeSmtpHost
          ? manual
            ? smtpSecurity
            : (suggestion?.smtpSecurity ?? smtpSecurity)
          : null,
      },
      password,
    });
    setBusy(false);
    // ⚠ Cleared whether it succeeded or failed. Leaving the password in React
    // state after a failure keeps it in the JS heap for the life of the view,
    // and 10 §2.2 already concedes more of that exposure than anyone would like.
    setPassword("");
    if (!res) {
      setOutcome({ kind: "failed", detail: "the host is not available" } as SetupOutcome);
      return;
    }
    setOutcome(res);
    if (res.kind === "created") onAdded();
  };

  return (
    <section className="onboarding-screen">
      <h2>Add your mail account</h2>

      <div className="ob-providers" role="group" aria-label="Quick provider presets">
        {[
          { label: "iCloud", domain: "icloud.com" },
          { label: "Gmail", domain: "gmail.com" },
          { label: "Outlook", domain: "outlook.com" },
          { label: "Fastmail", domain: "fastmail.com" },
        ].map((p) => (
          <button
            key={p.domain}
            type="button"
            className="btn ob-provider-pill"
            onClick={() => {
              const local = email.includes("@") ? email.split("@")[0] : email.trim();
              setEmail(`${local || "you"}@${p.domain}`);
            }}
          >
            {p.label}
          </button>
        ))}
      </div>

      <label htmlFor={`${idPrefix}-email`}>Email address</label>
      <input id={`${idPrefix}-email`} type="email" value={email} autoComplete="username"
             onChange={(e) => setEmail(e.target.value)} />

      {/* FR-1.2: "show which method succeeded". */}
      {suggestion && !manual && (
        <p className="onboarding-note" data-method={suggestion.method}>
          {suggestion.method === "provider"
            ? suggestion.smtpHost
              ? `Settings for ${suggestion.provider} — IMAP ${suggestion.host}:${suggestion.port} (${suggestion.username}), SMTP ${suggestion.smtpHost}:${suggestion.smtpPort} (${suggestion.smtpUsername}).`
              : `Settings for ${suggestion.provider} — ${suggestion.host}:${suggestion.port}, signing in as ${suggestion.username}.`
            : suggestion.method === "well-known"
              ? // ⚠ A well-known host we RECOGNISE is not "no settings are
                // published" — that sentence was shown for Gmail, which is the
                // most recognisable provider there is. Caught on the rig.
                suggestion.provider
                ? `${suggestion.provider} — ${suggestion.host}:${suggestion.port}, SMTP ${suggestion.smtpHost}:${suggestion.smtpPort}.`
                : `No settings are published for this domain. Trying IMAP ${suggestion.host}:${suggestion.port} and SMTP ${suggestion.smtpHost}:${suggestion.smtpPort} — correct it below if that is wrong.`
              : "Enter your server settings below."}
        </p>
      )}

      {/* ⚠⚠ 03 §14's OAuth branch. The password field is REPLACED, not disabled
          beside the button: Gmail and Outlook.com accept neither a password nor
          an app-specific one over IMAP, so a field here is one that cannot
          work — and a disabled field still tells the user a password exists. */}
      {oauth && (
        <>
          <p className="onboarding-note" data-oauth="true">
            {suggestion?.provider ?? "This provider"} signs you in through your
            browser. Lamb Mail never sees your password.
          </p>
          <button type="button" id={`${idPrefix}-oauth`} disabled={busy || !email.includes("@")}
                  onClick={() => void signInWithProvider()}>
            {busy
              ? "Waiting for your browser…"
              : `Sign in with ${suggestion?.provider ?? "your provider"}`}
          </button>
        </>
      )}

      {!oauth && (
        <>
          <label htmlFor={`${idPrefix}-password`}>Password</label>
          <input id={`${idPrefix}-password`} type="password" value={password}
                 autoComplete="current-password"
                 onChange={(e) => setPassword(e.target.value)} />
        </>
      )}
      {!oauth && suggestion?.provider === "iCloud" && (
        // FR-1.4a: "Setup guides the user to appleid.apple.com and explains the
        // 2FA prerequisite."
        <p className="onboarding-note">
          iCloud needs an <strong>app-specific password</strong>, not your Apple
          Account password. Create one at appleid.apple.com; it requires
          two-factor authentication to be on.
        </p>
      )}

      <button type="button" className="linklike" onClick={() => setManual(!manual)}>
        {manual ? "Use suggested settings" : "Set up manually"}
      </button>

      {manual && (
        <div className="onboarding-manual">
          <label htmlFor={`${idPrefix}-host`}>IMAP server</label>
          <input id={`${idPrefix}-host`} value={host}
                 onChange={(e) => edit("host", setHost)(e.target.value)} />
          {/* ⚠⚠ THERE WAS NO CONTROL HERE UNTIL 2026-09-02, and the comment
              that stood in its place read: "No 'use SSL' checkbox, and that is
              deliberate. 10 §3 has no cleartext path and `Security` has no
              variant for one, so a checkbox here would be a control that
              cannot be switched off — which is worse than no control, because
              it implies it can."
              ❗ The REASONING was right and its PREMISE expired: `Security`
              gained `StartTls` when session 32's transport landed. Kept here
              rather than deleted, because the argument still governs the shape
              of what replaced it — this is a picker between two transports the
              build can genuinely drive, NOT a checkbox implying a cleartext
              mode that does not exist.
              ⚠ It is a picker rather than an inference from the port number,
              because guessing a security property from a number is the guess
              this codebase keeps refusing to make. */}
          <label htmlFor={`${idPrefix}-security`}>Connection security</label>
          <select id={`${idPrefix}-security`} value={security}
                  onChange={(e) => chooseSecurity(e.target.value)}>
            <option value="implicit_tls">TLS — encrypted from the first byte</option>
            <option value="start_tls">STARTTLS — upgrade before signing in</option>
          </select>
          <label htmlFor={`${idPrefix}-port`}>Port</label>
          <input id={`${idPrefix}-port`} value={port} inputMode="numeric"
                 onChange={(e) => edit("port", setPort)(e.target.value)} />
          <label htmlFor={`${idPrefix}-username`}>Username</label>
          <input id={`${idPrefix}-username`} value={username}
                 onChange={(e) => edit("username", setUsername)(e.target.value)} />
          <label htmlFor={`${idPrefix}-smtp-host`}>SMTP server</label>
          <input id={`${idPrefix}-smtp-host`} value={smtpHost}
                 onChange={(e) => edit("smtpHost", setSmtpHost)(e.target.value)} />
          <label htmlFor={`${idPrefix}-smtp-security`}>SMTP security</label>
          <select id={`${idPrefix}-smtp-security`} value={smtpSecurity}
                  onChange={(e) => chooseSmtpSecurity(e.target.value)}>
            <option value="implicit_tls">TLS — encrypted from the first byte</option>
            <option value="start_tls">STARTTLS — upgrade before signing in</option>
          </select>
          <label htmlFor={`${idPrefix}-smtp-port`}>SMTP port</label>
          <input id={`${idPrefix}-smtp-port`} value={smtpPort} inputMode="numeric"
                 onChange={(e) => edit("smtpPort", setSmtpPort)(e.target.value)} />
          <label htmlFor={`${idPrefix}-smtp-username`}>SMTP username</label>
          <input id={`${idPrefix}-smtp-username`} value={smtpUsername}
                 onChange={(e) => edit("smtpUsername", setSmtpUsername)(e.target.value)} />
          {/* ⚠⚠ THIS SAID "Connections always use TLS with certificate
              validation on. There is no setting for that." The first sentence
              is STILL TRUE and the second stopped being true above it.
              ⚠ What replaces it keeps the true half and says what the new
              control does NOT do, because the risk of a STARTTLS option is a
              user assuming it means "try TLS, carry on without it" — which is
              exactly what this build refuses to do. */}
          <p className="onboarding-note">
            Both options require TLS with certificate validation on. STARTTLS
            upgrades the connection before your password is sent, and fails
            rather than continuing if the server will not. There is no
            cleartext option.
          </p>
        </div>
      )}

      {/* ⚠ Hidden for OAuth rather than disabled: the "Add account" button
          submits a password, and for these accounts there is none to submit.
          Leaving it visible-but-dead gives the user a second thing to click
          that will never do anything. */}
      {!oauth && (
        <button type="button" disabled={busy || !email || !password}
                onClick={() => void submit()}>
          {busy ? "Signing in…" : "Add account"}
        </button>
      )}

      {outcome && outcome.kind === "signInRejected" && (
        // ⚠ Its own message, because it is the one failure retyping fixes.
        <p className="onboarding-error" role="alert">
          The server did not accept that password. {outcome.detail}
        </p>
      )}
      {/* ⚠⚠ THE PREFIX WAS "Could not reach the server." UNCONDITIONALLY, and
          the rig showed it in front of "this build has no OAuth client id
          registered for that provider" — a configuration refusal rendered as a
          network failure, which sends the user to check their connection. The
          `failed` variant was always the catch-all ("unreachable host, refused
          endpoint, no keyring"); the prefix quietly asserted one of them.
          ⚠ Caught by reading the screen. `tsc` was clean, the matrix was 74/74,
          and the sentence in front of the user was wrong. */}
      {outcome && outcome.kind === "failed" && (
        <p className="onboarding-error" role="alert">
          Could not add the account. {outcome.detail}
        </p>
      )}
      {outcome && outcome.kind === "created" && (
        <p className="onboarding-ok" role="status">
          Signed in as {outcome.username} on {outcome.host}.
        </p>
      )}

      {/* ⚠⚠ THIS SAID "Google and Outlook.com accounts are not supported yet"
          UNTIL 2026-08-20, and it was rendered on the RIG for a build that had
          just gained the whole flow. The claim was true when written; nothing
          re-read it when XOAUTH2, PKCE and the token exchange landed. It was
          caught by looking at the screen, not by `tsc` or the matrix — both of
          which were green with a false sentence in front of the user.
          ⚠ What replaces it is conditional on the BUILD's own answer, so it
          cannot go stale the same way: if no client id is registered, the
          sign-in refuses by name and says so here. */}
      {oauth && !underTauri() && (
        <p className="onboarding-note">
          Sign-in needs the app shell — it opens your browser and listens for
          the reply.
        </p>
      )}
      {!underTauri() && (
        <p className="onboarding-note">Not running under the app shell — accounts cannot be created here.</p>
      )}
    </section>
  );
}
