//! Prove 04 §2.5's IDLE against a real server.
//!
//! ⚠ An EXAMPLE, driven by `packaging/imap-idle-live.sh`, because it needs a
//! Dovecot and a second connection to deliver mail into the idling mailbox.
//!
//! ⚠⚠ THE POINT IS THE THREE-WAY WAIT. Anyone can show an EXISTS arriving. What
//! this has to show is that while blocked on the socket the loop still honours
//! a cancellation and a local wakeup — because that is the property HANDOFF
//! said a blocking seam could not have, and the reason an async runtime was
//! believed to be owed.

use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lm_imap::{Session, Waiting, Woke};

fn open(host: &str, port: u16) -> std::io::Result<(TcpStream, TcpStream)> {
    let s = TcpStream::connect((host, port))?;
    s.set_read_timeout(Some(Duration::from_secs(30)))?;
    let w = s.try_clone()?;
    Ok((s, w))
}

const MSG: &str = "From: Dov Peled <dov@example.com>\r\n\
                   To: Test User <test@example.test>\r\n\
                   Subject: Arrived while idling\r\n\
                   Date: Tue, 04 Aug 2026 11:15:00 +0000\r\n\
                   Message-ID: <idle-1@example.com>\r\n\
                   \r\n\
                   delivered by a second connection\r\n";

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 5 {
        eprintln!("usage: idle-live <host> <port> <user> <pass>");
        std::process::exit(2);
    }
    let (host, port, user, pass) = (
        a[1].clone(),
        a[2].parse::<u16>().expect("port"),
        a[3].clone(),
        a[4].clone(),
    );

    let mut ok = 0usize;
    let mut wrong = 0usize;
    let mut check = |name: &str, good: bool, detail: String| {
        if good {
            ok += 1;
            println!("  ok    {name}  ({detail})");
        } else {
            wrong += 1;
            println!("  WRONG {name}  ({detail})");
        }
    };

    // The idling connection.
    let (r, w) = open(&host, port).expect("connect");
    let sock = r.try_clone().expect("clone for timeout control");
    let mut s = Session::connect(r, w).expect("greeting");
    s.login(&user, &pass).expect("login");
    let sel = s.select("INBOX", None).expect("select");
    let before = sel.exists;

    // --- branch 1: a real arrival wakes the wait -----------------------------
    let tag = s.client_mut().idle_start().expect("IDLE");

    // A SECOND connection delivers mail while the first is idling. ⚠ This is
    // what makes the run real: a self-delivered message would prove only that
    // the client can read its own echo.
    let deliverer = std::thread::spawn({
        let (host, user, pass) = (host.clone(), user.clone(), pass.clone());
        move || {
            std::thread::sleep(Duration::from_millis(400));
            let (r2, w2) = open(&host, port).expect("connect (deliver)");
            let mut d = Session::connect(r2, w2).expect("greeting (deliver)");
            d.login(&user, &pass).expect("login (deliver)");
            d.client_mut()
                .execute(lm_imap::Command::with_literal(
                    "APPEND \"INBOX\" ",
                    MSG.as_bytes().to_vec(),
                ))
                .expect("append")
                .into_ok()
                .expect("append ok");
            d.logout();
        }
    });

    let never = || false;
    let set_to = |d: Duration| sock.set_read_timeout(Some(d));
    let started = Instant::now();
    let woke = lm_imap::idle_wait(
        s.client_mut(),
        &Waiting {
            set_read_timeout: &set_to,
            cancelled: &never,
            wake: &never,
            poll: Duration::from_millis(200),
            limit: Duration::from_secs(30),
        },
    )
    .expect("wait");
    let elapsed = started.elapsed();
    deliverer.join().expect("deliverer");

    match &woke {
        Woke::Activity(us) => {
            let changed = us.iter().filter(|u| lm_imap::is_mailbox_change(u)).count();
            check(
                "a message delivered by ANOTHER connection wakes the IDLE",
                changed >= 1,
                format!(
                    "{} untagged, {changed} change(s), after {elapsed:?}",
                    us.len()
                ),
            );
        }
        other => check(
            "a message delivered by ANOTHER connection wakes the IDLE",
            false,
            format!("woke as {other:?} after {elapsed:?}"),
        ),
    }
    s.client_mut().idle_done(tag).expect("DONE");

    // The mailbox really did grow.
    let sel2 = s.select("INBOX", None).expect("reselect");
    check(
        "the arrival is visible after DONE",
        sel2.exists > before,
        format!("EXISTS {before} -> {}", sel2.exists),
    );

    // --- branch 2: cancellation, while genuinely blocked on the socket -------
    // ⚠ Nothing is being delivered now, so the loop is asleep in `read`. This
    // is the case HANDOFF said a blocking seam could not serve.
    let tag = s.client_mut().idle_start().expect("IDLE 2");
    let flag = Arc::new(AtomicBool::new(false));
    let setter = {
        let flag = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            flag.store(true, Ordering::SeqCst);
        })
    };
    let cancelled = {
        let flag = flag.clone();
        move || flag.load(Ordering::SeqCst)
    };
    let started = Instant::now();
    let woke = lm_imap::idle_wait(
        s.client_mut(),
        &Waiting {
            set_read_timeout: &set_to,
            cancelled: &cancelled,
            wake: &never,
            poll: Duration::from_millis(200),
            limit: Duration::from_secs(30),
        },
    )
    .expect("wait 2");
    let latency = started.elapsed();
    setter.join().unwrap();

    check(
        "a cancellation interrupts a wait that is blocked on the socket",
        matches!(woke, Woke::Cancelled),
        format!("{woke:?} after {latency:?}"),
    );
    // ⚠ The bound is the POLL interval plus slack, and it is asserted rather
    // than admired: the whole trade of this design is latency for simplicity,
    // so the latency is a number the run has to produce.
    check(
        "cancellation latency is bounded by the poll interval",
        latency < Duration::from_millis(1500),
        format!("{latency:?} with poll=200ms, trigger at 600ms"),
    );
    s.client_mut().idle_done(tag).expect("DONE 2");
    s.logout();

    println!();
    println!("{} checks, {wrong} wrong", ok + wrong);
    if wrong > 0 {
        std::process::exit(1);
    }
}
