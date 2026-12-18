//! 10 §2.3's *"loopback redirect on `127.0.0.1:<ephemeral>`"*.
//!
//! ⚠⚠ **HAND-ROLLED, AND THAT IS A DECISION.** This serves exactly one request
//! — a `GET` with a query string, answered with a fixed page — and pulling in
//! an HTTP *server* to do it would add a dependency surface far larger than the
//! sixty lines below, on a listener that is open for the length of one sign-in.
//! The HTTP *client* went the other way (`lm-policy` takes `reqwest`) because
//! there the enforcement rule needs a nameable crate to gate.
//!
//! ⚠ The parsing is deliberately minimal and refuses anything it does not
//! recognise. It is not a web server and must never grow into one.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

/// What the provider redirected back with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

/// A listener bound to an ephemeral loopback port.
pub struct RedirectListener {
    listener: TcpListener,
    redirect_uri: String,
}

/// ⚠ A request line longer than this is refused rather than read. The
/// authorization code is a few hundred bytes; anything reaching this is not the
/// browser we opened.
const MAX_REQUEST_LINE: u64 = 8192;

/// How often the accept loop looks, which is the cancellation latency and NOT
/// the timeout. See [`RedirectListener::wait`].
const POLL: Duration = Duration::from_millis(50);

impl RedirectListener {
    /// Bind `127.0.0.1:0` and let the OS choose the port.
    ///
    /// ⚠⚠ **`127.0.0.1`, never `0.0.0.0`.** The authorization code arrives in
    /// this URL, and a listener on all interfaces publishes the one-time code
    /// to the local network for the length of the sign-in. 10 §2.3 says
    /// loopback and it means the interface, not just the name.
    /// ⚠ `Ipv4Addr::LOCALHOST` rather than `"localhost"`: the name can resolve
    /// to `::1` first, and a provider redirecting to `127.0.0.1` would then
    /// reach nothing.
    pub fn bind() -> std::io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        let port = listener.local_addr()?.port();
        Ok(RedirectListener {
            listener,
            redirect_uri: format!("http://127.0.0.1:{port}/"),
        })
    }

    /// The exact string to send as `redirect_uri`.
    ///
    /// ⚠ Providers match this **byte for byte** against the registered value,
    /// so it is produced here rather than rebuilt by the caller.
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Wait for the browser to arrive, answer it, and return what it carried.
    ///
    /// ⚠⚠ The timeout is the whole point of taking one: a user who closes the
    /// browser without deciding never produces a redirect, and a blocking
    /// `accept` would leave the thread parked for the life of the process.
    /// ⚠⚠ **THE LISTENER IS NON-BLOCKING AND THE LOOP POLLS, and the first
    /// version of this function got that wrong in a way worth recording.** It
    /// checked the deadline and then called a BLOCKING `accept()`, so with no
    /// redirect ever arriving the deadline check ran exactly once and the
    /// thread parked forever. Every observable property was right — the
    /// argument existed, the error type existed, the check was written — and
    /// the timeout was decorative.
    /// ⚠ It was caught by its own test HANGING, not by an assertion: a test
    /// that bounds a wait can only fail that way, which is how `lm-mime`'s
    /// infinite loop was found and why `perturb-store` P3/P7 score a timeout as
    /// red.
    pub fn wait(&self, timeout: Duration) -> std::io::Result<Redirect> {
        self.listener.set_nonblocking(true)?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if std::time::Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "no redirect arrived before the timeout",
                ));
            }
            match self.listener.accept() {
                Ok((stream, _)) => {
                    // ⚠⚠ THE ACCEPTED SOCKET INHERITS NON-BLOCKING on Linux, so
                    // without this the read below returns `WouldBlock`
                    // immediately and every redirect is discarded as
                    // unparseable — a sign-in that times out while the browser
                    // sits on the success page.
                    stream.set_nonblocking(false)?;
                    match self.serve(stream) {
                        // ⚠ A connection that carried nothing usable is IGNORED
                        // rather than fatal: browsers open speculative
                        // connections and fetch `/favicon.ico`, and treating
                        // the first of those as the answer would abandon a
                        // sign-in that is going fine.
                        Ok(None) => continue,
                        Ok(Some(r)) => return Ok(r),
                        Err(_) => continue,
                    }
                }
                // ⚠ `POLL` is the latency, not the timeout — the same split
                // `lm_imap::idle_wait` makes between how often it looks and how
                // long it is willing to wait.
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(POLL);
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn serve(&self, mut stream: TcpStream) -> std::io::Result<Option<Redirect>> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut line = String::new();
        BufReader::new(stream.try_clone()?)
            .take(MAX_REQUEST_LINE)
            .read_line(&mut line)?;

        // `GET /?code=…&state=… HTTP/1.1`
        let target = line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_string();
        let parsed = parse_redirect(&target);

        let body = match &parsed {
            Some(r) if r.error.is_some() => "Sign-in was refused. You can close this window.",
            Some(_) => "Signed in. You can close this window and return to Lamb Mail.",
            None => "Not found.",
        };
        let status = if parsed.is_some() {
            "200 OK"
        } else {
            "404 Not Found"
        };
        // ⚠ `Connection: close` and an explicit length: without them the
        // browser holds the socket open and the page never finishes rendering,
        // which reads to the user as a sign-in that hung at the last step.
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.flush();
        Ok(parsed)
    }
}

/// Pull `code`/`state`/`error` out of a request target.
///
/// ⚠ Returns `None` for anything that is not a query-carrying request, so
/// `/favicon.ico` cannot be mistaken for an answer.
fn parse_redirect(target: &str) -> Option<Redirect> {
    let (_, query) = target.split_once('?')?;
    // ⚠ Parsed against a fixed base rather than by hand: `url` is already this
    // workspace's parser and hand-rolling percent-decoding here is how a `+`
    // in a code becomes a space.
    let parsed = url::Url::parse(&format!("http://127.0.0.1/?{query}")).ok()?;
    let mut out = Redirect {
        code: None,
        state: None,
        error: None,
    };
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => out.code = Some(v.into_owned()),
            "state" => out.state = Some(v.into_owned()),
            "error" => out.error = Some(v.into_owned()),
            _ => {}
        }
    }
    if out.code.is_none() && out.error.is_none() {
        return None;
    }
    Some(out)
}

use std::io::Read as _;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_redirect_target_yields_its_code_and_state() {
        let r = parse_redirect("/?code=abc123&state=xyz").expect("parsed");
        assert_eq!(r.code.as_deref(), Some("abc123"));
        assert_eq!(r.state.as_deref(), Some("xyz"));
        assert!(r.error.is_none());
    }

    /// ⚠ The user declining is a normal outcome and arrives as `error`, with no
    /// `code`. A parser requiring `code` would treat it as noise and the sign-in
    /// would hang until the timeout instead of reporting what happened.
    #[test]
    fn a_refusal_is_parsed_rather_than_ignored() {
        let r = parse_redirect("/?error=access_denied&state=xyz").expect("parsed");
        assert_eq!(r.error.as_deref(), Some("access_denied"));
        assert!(r.code.is_none());
    }

    /// ⚠⚠ Browsers open speculative connections and fetch `/favicon.ico`.
    /// Treating the first of those as the answer abandons a sign-in that is
    /// going fine.
    #[test]
    fn a_request_with_no_code_or_error_is_not_an_answer() {
        assert!(parse_redirect("/favicon.ico").is_none());
        assert!(parse_redirect("/").is_none());
        assert!(parse_redirect("/?utm_source=x").is_none());
    }

    /// ⚠ Percent-decoding is the parser's, not ours. A code containing `%2F`
    /// hand-decoded wrong is a code the token endpoint rejects, at the end of a
    /// flow the user has completed.
    #[test]
    fn a_percent_encoded_code_is_decoded() {
        let r = parse_redirect("/?code=a%2Fb%3Dc&state=s").expect("parsed");
        assert_eq!(r.code.as_deref(), Some("a/b=c"));
    }

    /// ⚠⚠ Loopback means the INTERFACE, not just the name. A listener on
    /// `0.0.0.0` publishes the one-time authorization code to the local network
    /// for the length of the sign-in.
    #[test]
    fn the_listener_binds_loopback_only_and_an_ephemeral_port() {
        let l = RedirectListener::bind().expect("bind");
        let addr = l.listener.local_addr().expect("addr");
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST, "must not be 0.0.0.0");
        assert_ne!(addr.port(), 0, "the OS must have chosen a real port");
        assert_eq!(
            l.redirect_uri(),
            &format!("http://127.0.0.1:{}/", addr.port())
        );
    }

    /// End to end over a real socket: the browser's GET goes in, the redirect
    /// comes out, and the page is actually served.
    #[test]
    fn a_real_request_on_the_socket_is_parsed_and_answered() {
        let l = RedirectListener::bind().expect("bind");
        let uri = l.redirect_uri().to_string();
        let port: u16 = uri
            .trim_end_matches('/')
            .rsplit(':')
            .next()
            .unwrap()
            .parse()
            .unwrap();

        let client = std::thread::spawn(move || {
            let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
            s.write_all(b"GET /?code=THECODE&state=THESTATE HTTP/1.1\r\nHost: x\r\n\r\n")
                .expect("write");
            let mut body = String::new();
            s.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let _ = s.read_to_string(&mut body);
            body
        });

        let got = l.wait(Duration::from_secs(10)).expect("redirect");
        assert_eq!(got.code.as_deref(), Some("THECODE"));
        assert_eq!(got.state.as_deref(), Some("THESTATE"));

        // ⚠ The browser must get a real response, not a dropped socket: an
        // unanswered request renders as a failed page at the last step of a
        // sign-in that in fact succeeded.
        let page = client.join().expect("client thread");
        assert!(page.contains("200 OK"), "no status line: {page:?}");
        assert!(page.contains("close this window"), "no page body: {page:?}");
    }

    /// ⚠⚠ A user who closes the browser without deciding never produces a
    /// redirect. Without this the thread parks for the life of the process.
    #[test]
    fn waiting_gives_up_rather_than_parking_forever() {
        let l = RedirectListener::bind().expect("bind");
        let started = std::time::Instant::now();
        let e = l
            .wait(Duration::from_millis(200))
            .expect_err("must time out");
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the timeout must be the one we asked for"
        );
    }
}
