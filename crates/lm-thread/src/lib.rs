//! Threading — [04 §5](../../../docs/04-mail-engine.md#5-threading-fr-42).
//!
//! The JWZ algorithm with the three modern adjustments 04 §5 specifies, over a
//! set of message summaries. **No I/O.** It takes what a parser produced and
//! returns assignments for something else to store, which is why it is a crate
//! with no dependencies rather than a module inside `lm-ingest`.
//!
//! # The adjustment that matters most
//!
//! Classic JWZ finishes by grouping remaining roots that share a base subject.
//! On real mail that is a disaster: **"Re: Hi" from thirty unrelated senders
//! becomes one thread.** 04 §5 gates it on two further conditions, and both are
//! required here:
//!
//! - the roots are within a **90-day window**, and
//! - they **share at least one participant**.
//!
//! ⚠ Subject grouping is the only step that can merge conversations that never
//! referenced each other, so it is the only step that can be *wrong* rather than
//! merely incomplete. Everything above it follows `References`, which a sender
//! has to have written.
//!
//! # What this deliberately does not decide
//!
//! **Batch or incremental.** This is the batch algorithm, which is what JWZ is
//! and what 04 §5 describes. A sync engine receiving one message re-threads that
//! message together with everything already sharing a thread with anything it
//! references — a set this crate cannot compute because it cannot see the store.
//! Making that call belongs with the code that has the store.

#![forbid(unsafe_code)]

use std::collections::HashMap;

/// What threading needs to know about one message.
///
/// Deliberately not `IngestMessage`: this crate does not depend on the store's
/// row shape, and threading needs six fields out of twenty-odd.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// The caller's identifier. Opaque here — a `messages.id`, or an index.
    pub id: i64,
    /// RFC 5322 `Message-ID`, unwrapped (no angle brackets). `None` is common
    /// and is not an error.
    pub message_id: Option<String>,
    /// `References`, oldest first, unwrapped.
    pub references: Vec<String>,
    /// `In-Reply-To`, unwrapped.
    pub in_reply_to: Option<String>,
    /// RFC 5256 base subject — `lm_mime::base_subject`.
    pub base_subject: Option<String>,
    /// Epoch seconds. `date_received`, because the sender's clock is optional
    /// and frequently wrong and this drives a 90-day window.
    pub date: i64,
    /// Lower-cased addresses of everyone on the message — from, to, cc.
    pub participants: Vec<String>,
    /// `X-GM-THRID` / JMAP `threadId` when the server is authoritative.
    pub remote_thread_id: Option<String>,
}

/// One thread, as computed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    /// The `Summary::id` of the oldest message — 06 §3.2's `root_message_id`.
    pub root: i64,
    /// Every member, oldest first.
    pub members: Vec<i64>,
    pub base_subject: Option<String>,
    pub remote_thread_id: Option<String>,
    pub last_date: i64,
    /// Deduped, in first-seen order.
    pub participants: Vec<String>,
}

/// 04 §5 rule 3's window. Ninety days, in seconds.
pub const SUBJECT_WINDOW_SECS: i64 = 90 * 24 * 60 * 60;

/// Threads a batch of messages.
///
/// Deterministic: the output order and each thread's membership depend only on
/// the input, never on hash iteration order. A threading algorithm that shuffled
/// between runs would make every regression test flap.
pub fn thread(messages: &[Summary]) -> Vec<Thread> {
    let mut uf = UnionFind::new(messages.len());

    // Where each Message-ID was seen. First wins — a duplicated Message-ID is a
    // real thing (resent mail, and a spoofing technique) and the earlier message
    // is the one references were written against.
    let mut by_msgid: HashMap<&str, usize> = HashMap::new();
    for (i, m) in messages.iter().enumerate() {
        if let Some(id) = m.message_id.as_deref() {
            if !id.is_empty() {
                by_msgid.entry(id).or_insert(i);
            }
        }
    }

    // --- 04 §5 rule 1: the reference graph --------------------------------
    //
    // ⚠ `References` is authoritative and `In-Reply-To` only supplies the parent
    // when References is absent or truncated. Trusting In-Reply-To first breaks
    // threads that a mailing list rewrote, which is most of them.
    for (i, m) in messages.iter().enumerate() {
        let mut linked = false;
        for r in &m.references {
            if let Some(&j) = by_msgid.get(r.as_str()) {
                uf.union(i, j);
                linked = true;
            }
        }
        if !linked {
            if let Some(irt) = m.in_reply_to.as_deref() {
                if let Some(&j) = by_msgid.get(irt) {
                    uf.union(i, j);
                }
            }
        }
    }

    // --- 04 §5 rule 4: a server thread id outranks everything -------------
    //
    // Done before subject grouping so that a server's answer cannot be
    // *extended* by a subject match it never intended.
    let mut by_remote: HashMap<&str, usize> = HashMap::new();
    for (i, m) in messages.iter().enumerate() {
        if let Some(t) = m.remote_thread_id.as_deref() {
            if !t.is_empty() {
                match by_remote.get(t) {
                    Some(&j) => uf.union(i, j),
                    None => {
                        by_remote.insert(t, i);
                    }
                }
            }
        }
    }

    // --- 04 §5 rule 3: subject grouping, gated ----------------------------
    //
    // ⚠⚠ THE ONLY STEP THAT CAN MERGE CONVERSATIONS THAT NEVER REFERENCED EACH
    // OTHER, and therefore the only one that can be wrong rather than merely
    // incomplete. Unbounded, it turns "Re: Hi" from thirty senders into one
    // thread. Both gates are required, not either.
    let roots = group_roots(&mut uf, messages);
    for (a, b) in candidate_pairs(&roots) {
        let (ra, rb) = (&roots[a], &roots[b]);
        if ra.base_subject.is_none() || ra.base_subject != rb.base_subject {
            continue;
        }
        // A server that named a thread has already spoken; do not extend it.
        if ra.remote_thread_id.is_some() || rb.remote_thread_id.is_some() {
            continue;
        }
        if (ra.newest - rb.newest).abs() > SUBJECT_WINDOW_SECS
            && (ra.oldest - rb.oldest).abs() > SUBJECT_WINDOW_SECS
        {
            continue;
        }
        if !shares_participant(&ra.participants, &rb.participants) {
            continue;
        }
        uf.union(ra.member, rb.member);
    }

    // --- collect ----------------------------------------------------------
    let mut order: Vec<usize> = Vec::new();
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..messages.len() {
        let root = uf.find(i);
        if !groups.contains_key(&root) {
            order.push(root);
        }
        groups.entry(root).or_default().push(i);
    }

    order
        .into_iter()
        .map(|root| {
            let mut members = groups.remove(&root).unwrap_or_default();
            // Oldest first, with the input index as a stable tiebreak.
            members.sort_by_key(|&i| (messages[i].date, i));
            let first = members[0];
            let mut participants: Vec<String> = Vec::new();
            let mut subject = None;
            let mut remote = None;
            for &i in &members {
                for p in &messages[i].participants {
                    if !participants.iter().any(|q| q == p) {
                        participants.push(p.clone());
                    }
                }
                if subject.is_none() {
                    subject = messages[i].base_subject.clone();
                }
                if remote.is_none() {
                    remote = messages[i].remote_thread_id.clone();
                }
            }
            Thread {
                root: messages[first].id,
                last_date: members.iter().map(|&i| messages[i].date).max().unwrap_or(0),
                members: members.iter().map(|&i| messages[i].id).collect(),
                base_subject: subject,
                remote_thread_id: remote,
                participants,
            }
        })
        .collect()
}

/// Per-group facts the subject gate needs.
struct RootInfo {
    member: usize,
    base_subject: Option<String>,
    remote_thread_id: Option<String>,
    oldest: i64,
    newest: i64,
    participants: Vec<String>,
}

fn group_roots(uf: &mut UnionFind, messages: &[Summary]) -> Vec<RootInfo> {
    let mut index: HashMap<usize, usize> = HashMap::new();
    let mut out: Vec<RootInfo> = Vec::new();
    for (i, m) in messages.iter().enumerate() {
        let root = uf.find(i);
        match index.get(&root) {
            Some(&slot) => {
                let r = &mut out[slot];
                r.oldest = r.oldest.min(m.date);
                r.newest = r.newest.max(m.date);
                if r.base_subject.is_none() {
                    r.base_subject.clone_from(&m.base_subject);
                }
                if r.remote_thread_id.is_none() {
                    r.remote_thread_id.clone_from(&m.remote_thread_id);
                }
                for p in &m.participants {
                    if !r.participants.iter().any(|q| q == p) {
                        r.participants.push(p.clone());
                    }
                }
            }
            None => {
                index.insert(root, out.len());
                out.push(RootInfo {
                    member: i,
                    base_subject: m.base_subject.clone(),
                    remote_thread_id: m.remote_thread_id.clone(),
                    oldest: m.date,
                    newest: m.date,
                    participants: m.participants.clone(),
                });
            }
        }
    }
    out
}

/// Every unordered pair of roots, in a deterministic order.
///
/// ⚠ Quadratic, and bounded in practice by the caller's batch rather than by the
/// mailbox — 04 §5's grouping is over *remaining roots*, and a batch that is one
/// mailbox of 200k unrelated messages would be 2×10^10 pairs. The caller decides
/// the batch; this is where that decision shows up as a cost.
fn candidate_pairs(roots: &[RootInfo]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for a in 0..roots.len() {
        for b in (a + 1)..roots.len() {
            out.push((a, b));
        }
    }
    out
}

fn shares_participant(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| b.iter().any(|y| x == y))
}

/// Union-find with path halving. Small, and here rather than as a dependency
/// because it is fifteen lines.
struct UnionFind {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        UnionFind {
            parent: (0..n).collect(),
            rank: vec![0; n],
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let (mut ra, mut rb) = (self.find(a), self.find(b));
        if ra == rb {
            return;
        }
        if self.rank[ra] < self.rank[rb] {
            std::mem::swap(&mut ra, &mut rb);
        }
        self.parent[rb] = ra;
        if self.rank[ra] == self.rank[rb] {
            self.rank[ra] += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;

    /// ⚠ **Each message gets a DISTINCT participant**, so rule 3's subject
    /// grouping cannot fire by accident. The first version of this helper gave
    /// them all the same participant and the same subject, which meant subject
    /// grouping re-merged whatever the reference graph had failed to link — and
    /// three perturbations came back STILL GREEN because the tests could not
    /// tell "References worked" from "everything merged anyway". Tests that
    /// want grouping set participants explicitly.
    fn msg(id: i64, mid: &str, date: i64) -> Summary {
        Summary {
            id,
            message_id: Some(mid.to_string()),
            date,
            base_subject: Some("Subject".into()),
            participants: vec![format!("p{id}@e.example")],
            ..Default::default()
        }
    }

    fn ids(t: &Thread) -> Vec<i64> {
        t.members.clone()
    }

    fn threads_of(m: &[Summary]) -> Vec<Vec<i64>> {
        let mut v: Vec<Vec<i64>> = thread(m).iter().map(ids).collect();
        v.sort();
        v
    }

    // --- rule 1: the reference graph ---------------------------------------

    #[test]
    fn a_reply_chain_threads_through_references() {
        let mut a = msg(1, "a@x", 0);
        let mut b = msg(2, "b@x", DAY);
        let mut c = msg(3, "c@x", 2 * DAY);
        b.references = vec!["a@x".into()];
        c.references = vec!["a@x".into(), "b@x".into()];
        a.references = vec![];
        assert_eq!(threads_of(&[a, b, c]), vec![vec![1, 2, 3]]);
    }

    #[test]
    fn in_reply_to_supplies_the_parent_when_references_is_absent() {
        let a = msg(1, "a@x", 0);
        let mut b = msg(2, "b@x", DAY);
        b.in_reply_to = Some("a@x".into());
        assert_eq!(threads_of(&[a, b]), vec![vec![1, 2]]);
    }

    /// ⚠ 04 §5 rule 1: `References` is AUTHORITATIVE and `In-Reply-To` only
    /// supplies the parent when References is absent or truncated. A mailing
    /// list that rewrote `In-Reply-To` must not be able to split a thread that
    /// `References` holds together.
    #[test]
    fn references_wins_over_a_rewritten_in_reply_to() {
        let mut a = msg(1, "a@x", 0);
        let mut b = msg(2, "b@x", DAY);
        let mut c = msg(3, "c@x", 2 * DAY);
        // ⚠ Distinct subjects, on purpose. The first version of this test gave
        // all three the same subject and the same participant, so rule 3
        // re-merged them into one thread and the assertion could not tell
        // "References won" from "everything merged". A fixture that cannot
        // distinguish the two answers is not testing the question.
        a.base_subject = Some("Thread A".into());
        c.base_subject = Some("Thread A".into());
        b.base_subject = Some("Thread B".into());
        c.references = vec!["a@x".into()];
        // A list rewrote this to point at an unrelated message.
        c.in_reply_to = Some("b@x".into());
        let out = threads_of(&[a, b, c]);
        assert_eq!(
            out,
            vec![vec![1, 3], vec![2]],
            "References did not win over the rewritten In-Reply-To"
        );
    }

    #[test]
    fn a_reference_to_a_message_we_do_not_have_starts_its_own_thread() {
        let mut a = msg(1, "a@x", 0);
        a.references = vec!["missing@elsewhere".into()];
        a.base_subject = Some("Alone".into());
        let mut b = msg(2, "b@x", DAY);
        b.references = vec!["also-missing@elsewhere".into()];
        b.base_subject = Some("Different".into());
        assert_eq!(threads_of(&[a, b]), vec![vec![1], vec![2]]);
    }

    /// A duplicated Message-ID is real — resent mail, and a spoofing technique.
    /// The first occurrence is the one references were written against.
    #[test]
    fn a_duplicated_message_id_resolves_to_the_first_occurrence() {
        let a = msg(1, "dup@x", 0);
        let b = msg(2, "dup@x", DAY);
        let mut c = msg(3, "c@x", 2 * DAY);
        c.references = vec!["dup@x".into()];
        let out = thread(&[a, b, c]);
        let with_c = out.iter().find(|t| t.members.contains(&3)).unwrap();
        assert!(
            with_c.members.contains(&1),
            "the reference resolved to the LAST duplicate, not the first: {:?}",
            with_c.members
        );
    }

    // --- rule 3: subject grouping, and its gates ---------------------------

    /// ⚠⚠ **THE CASE THAT MAKES THE GATES NECESSARY.** Unbounded subject
    /// grouping turns "Re: Hi" from thirty unrelated senders into one thread.
    /// Same subject, same week, no shared participant — and it must stay thirty
    /// threads.
    #[test]
    fn thirty_strangers_replying_to_hi_do_not_become_one_thread() {
        let messages: Vec<Summary> = (0..30)
            .map(|i| Summary {
                id: i,
                message_id: Some(format!("m{i}@x")),
                base_subject: Some("Hi".into()),
                date: i * 3_600,
                participants: vec![format!("stranger{i}@e.example")],
                ..Default::default()
            })
            .collect();
        assert_eq!(thread(&messages).len(), 30, "the subject gate did not hold");
    }

    /// And with both gates satisfied it does group, because that is what the
    /// step is for: a reply that lost its `References` on the way through a
    /// gateway still belongs to its conversation.
    #[test]
    fn a_reply_that_lost_its_references_regroups_by_subject_when_both_gates_pass() {
        let mut a = msg(1, "a@x", 0);
        a.participants = vec!["ada@e.example".into(), "bob@e.example".into()];
        let mut b = msg(2, "b@x", 3 * DAY);
        b.participants = vec!["bob@e.example".into(), "ada@e.example".into()];
        // No references at all — the gateway ate them.
        assert_eq!(threads_of(&[a, b]), vec![vec![1, 2]]);
    }

    /// ⚠ Gate one: the 90-day window. The same subject a year later is a
    /// different conversation — "Invoice" is the canonical example.
    #[test]
    fn the_same_subject_outside_the_ninety_day_window_does_not_group() {
        let mut a = msg(1, "a@x", 0);
        a.base_subject = Some("Invoice".into());
        a.participants = vec!["ada@e.example".into()];
        let mut b = msg(2, "b@x", 200 * DAY);
        b.base_subject = Some("Invoice".into());
        b.participants = vec!["ada@e.example".into()];
        assert_eq!(threads_of(&[a, b]), vec![vec![1], vec![2]]);
    }

    /// ⚠ Gate two: a shared participant. Same subject, same week, nobody in
    /// common.
    #[test]
    fn the_same_subject_with_no_shared_participant_does_not_group() {
        let mut a = msg(1, "a@x", 0);
        a.participants = vec!["ada@e.example".into()];
        let mut b = msg(2, "b@x", DAY);
        b.participants = vec!["zoe@e.example".into()];
        assert_eq!(threads_of(&[a, b]), vec![vec![1], vec![2]]);
    }

    /// Both gates are required, not either. This one passes the window and
    /// fails the participants; the previous pair does the reverse.
    #[test]
    fn a_missing_base_subject_never_groups() {
        let mut a = msg(1, "a@x", 0);
        let mut b = msg(2, "b@x", DAY);
        // Both other gates deliberately PASS, so only the subject gate can be
        // what refuses.
        a.participants = vec!["ada@e.example".into()];
        b.participants = vec!["ada@e.example".into()];
        a.base_subject = None;
        b.base_subject = None;
        assert_eq!(threads_of(&[a, b]), vec![vec![1], vec![2]]);
    }

    /// ⚠ Rule 3 compares **every pair of remaining roots**, not neighbouring
    /// ones. Here the first and third share a subject and the second does not,
    /// so an implementation that only compared adjacent roots would find no
    /// match at all — and the conversation would stay split with no sign that
    /// anything had gone wrong.
    #[test]
    fn subject_grouping_compares_every_pair_of_roots_not_just_neighbours() {
        let mut a = msg(1, "a@x", 0);
        let mut b = msg(2, "b@x", DAY);
        let mut c = msg(3, "c@x", 2 * DAY);
        a.base_subject = Some("Shared".into());
        c.base_subject = Some("Shared".into());
        b.base_subject = Some("Different".into());
        a.participants = vec!["ada@e.example".into()];
        c.participants = vec!["ada@e.example".into()];
        b.participants = vec!["zoe@e.example".into()];
        assert_eq!(
            threads_of(&[a, b, c]),
            vec![vec![1, 3], vec![2]],
            "non-adjacent roots were never compared"
        );
    }

    // --- rule 4: the server's answer ---------------------------------------

    #[test]
    fn a_server_thread_id_groups_messages_that_reference_nothing() {
        let mut a = msg(1, "a@x", 0);
        let mut b = msg(2, "b@x", 400 * DAY);
        a.base_subject = Some("One".into());
        b.base_subject = Some("Two".into());
        a.participants = vec!["ada@e.example".into()];
        b.participants = vec!["zoe@e.example".into()];
        a.remote_thread_id = Some("T1".into());
        b.remote_thread_id = Some("T1".into());
        assert_eq!(threads_of(&[a, b]), vec![vec![1, 2]]);
    }

    /// ⚠ A server that named a thread has spoken. Subject grouping must not
    /// EXTEND it with a message the server did not put there — 04 §5 rule 4
    /// says the server takes precedence, and precedence that can be added to is
    /// not precedence.
    #[test]
    fn subject_grouping_does_not_extend_a_server_named_thread() {
        let mut a = msg(1, "a@x", 0);
        a.remote_thread_id = Some("T1".into());
        a.participants = vec!["ada@e.example".into()];
        // Same subject, same week, shares a participant — everything the gate
        // asks for, except that the server did not include it.
        let mut b = msg(2, "b@x", DAY);
        b.participants = vec!["ada@e.example".into()];
        assert_eq!(threads_of(&[a, b]), vec![vec![1], vec![2]]);
    }

    // --- shape of the result -----------------------------------------------

    #[test]
    fn the_root_is_the_oldest_message_and_members_are_oldest_first() {
        let mut a = msg(1, "a@x", 5 * DAY);
        let mut b = msg(2, "b@x", DAY);
        let mut c = msg(3, "c@x", 3 * DAY);
        b.references = vec!["a@x".into()];
        c.references = vec!["a@x".into()];
        a.references = vec![];
        let t = &thread(&[a, b, c])[0];
        assert_eq!(t.members, vec![2, 3, 1], "not oldest-first");
        assert_eq!(t.root, 2, "the root is not the oldest message");
        assert_eq!(t.last_date, 5 * DAY);
    }

    #[test]
    fn participants_are_deduped_across_the_thread() {
        let mut a = msg(1, "a@x", 0);
        let mut b = msg(2, "b@x", DAY);
        a.participants = vec!["ada@e.example".into(), "bob@e.example".into()];
        b.participants = vec!["bob@e.example".into(), "carol@e.example".into()];
        b.references = vec!["a@x".into()];
        let t = &thread(&[a, b])[0];
        assert_eq!(
            t.participants,
            ["ada@e.example", "bob@e.example", "carol@e.example"]
        );
    }

    /// ⚠ A threading algorithm that shuffled between runs would make every
    /// regression test flap, and a "thread changed" bug impossible to bisect.
    #[test]
    fn membership_does_not_depend_on_input_order() {
        let mut base: Vec<Summary> = (0..12)
            .map(|i| {
                let mut m = msg(i, &format!("m{i}@x"), i * DAY);
                m.participants = vec![format!("p{}@e.example", i % 3)];
                m.base_subject = Some(format!("S{}", i % 3));
                if i >= 3 {
                    m.references = vec![format!("m{}@x", i - 3)];
                }
                m
            })
            .collect();
        let first = threads_of(&base);
        base.reverse();
        assert_eq!(
            threads_of(&base),
            first,
            "reversing the input changed the threads"
        );
        base.rotate_left(5);
        assert_eq!(
            threads_of(&base),
            first,
            "rotating the input changed the threads"
        );
    }

    #[test]
    fn degenerate_inputs_do_not_panic() {
        assert!(thread(&[]).is_empty());
        assert_eq!(thread(&[msg(1, "a@x", 0)]).len(), 1);
        // No Message-ID anywhere, and self-references.
        let mut a = Summary {
            id: 1,
            ..Default::default()
        };
        a.references = vec![String::new()];
        let mut b = Summary {
            id: 2,
            ..Default::default()
        };
        b.message_id = Some(String::new());
        b.in_reply_to = Some(String::new());
        assert_eq!(thread(&[a, b]).len(), 2, "empty ids linked two messages");

        let mut selfref = msg(3, "s@x", 0);
        selfref.references = vec!["s@x".into()];
        selfref.in_reply_to = Some("s@x".into());
        assert_eq!(thread(&[selfref]).len(), 1);
    }
}
