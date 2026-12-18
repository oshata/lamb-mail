# `lm-thread`

Threading — [04 §5](../../docs/04-mail-engine.md#5-threading-fr-42). The JWZ
algorithm with the three modern adjustments the spec names.

**No dependencies, no I/O.** It takes what a parser produced and returns
assignments for something else to store, which is why it is a crate rather than
a module inside `lm-ingest`. `lm_ingest::thread_messages` is what gives it a
store.

## The one step that can be wrong

Classic JWZ finishes by grouping remaining roots that share a base subject. On
real mail that is a disaster: **"Re: Hi" from thirty unrelated senders becomes
one thread**, and the user sees their mail swallowed into somebody else's
conversation. 04 §5 gates it on two further conditions and **both** are
required:

- the roots are within a **90-day window**, and
- they **share at least one participant**.

⚠️ Subject grouping is the only step that can merge conversations which never
referenced each other, so it is the only one that can be *wrong* rather than
merely incomplete. Everything above it follows `References`, which a sender had
to have written. `thirty_strangers_replying_to_hi_do_not_become_one_thread` is
the control, and `perturb-thread.sh` **P4** and **P5** remove one gate each.

## Three more things that are easy to get backwards

**`References` is authoritative; `In-Reply-To` only supplies the parent when
References is absent or truncated.** A mailing list that rewrote `In-Reply-To`
must not be able to split a thread `References` holds together — which is most
threads on most lists. **P2.**

**A server thread id outranks everything, and cannot be extended.** 04 §5 rule 4
gives the server precedence; precedence that subject grouping can add to is not
precedence. **P7.**

**A duplicated `Message-ID` resolves to the first occurrence.** Duplicates are
real — resent mail, and a spoofing technique — and the earlier message is the one
references were written against. **P3.**

## What this deliberately does not decide

**Batch or incremental.** This is the batch algorithm, which is what JWZ is and
what 04 §5 describes. A sync engine receiving one message has to re-thread it
together with everything already sharing a thread with anything it references —
a set this crate cannot compute, because it cannot see the store.
`lm_ingest::threading_closure` is where that call is made, and
`a_reply_arriving_alone_joins_the_thread_already_stored` is why it exists:
threading a subset **splits threads**, and the user experiences that as the reply
going missing.

⚠ `candidate_pairs` is quadratic in the number of remaining roots. The caller
chooses the batch, so that is where the cost shows up — a batch of one mailbox of
200k unrelated messages would be 2×10¹⁰ pairs.

## Testing

```sh
docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
  -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
  bash -lc 'export PATH=/root/.cargo/bin:$PATH; cargo test -p lm-thread'
```

```sh
docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
  -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
  bash packaging/perturb-thread.sh
```

⚠️ **Three rows came back STILL GREEN on the first run, and all three were the
same fixture flaw.** The test helper gave every message the same subject and the
same participant, so subject grouping re-merged whatever the perturbation had
broken — and the tests could not tell *"References worked"* from *"everything
merged anyway"*. Each message now gets a distinct participant by default, and
tests that want grouping set them explicitly.

## Deliberately not here

- **Empty-container pruning as JWZ describes it.** JWZ builds a container tree
  with placeholder nodes for referenced-but-absent messages, then prunes them.
  This uses union-find instead: the *set* of messages in a thread is identical,
  and 06 §3.2 stores a flat `thread_id` rather than a tree. The **parent-child
  shape** is what is lost, and nothing reads it yet — a threaded reading pane
  would need it back.
- **Any use of the sender's clock.** `Summary::date` is `date_received`, because
  a 90-day window driven by a header the sender controls is a window the sender
  controls.
