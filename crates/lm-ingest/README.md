# `lm-ingest`

The code that writes a message, and the three invariants it owns.

Spec: [06 §3](../../docs/06-data-model.md#3-schema). Evidence:
[ingest-2026-08-18.md](../../docs/spike/ingest-2026-08-18.md).

## Why this crate exists rather than being part of `lm-store`

[06 §3 sub-decision 4](../../docs/06-data-model.md) put ICU sort-key generation
in ingest so that `lm-store` can stay `#![forbid(unsafe_code)]` and run its
tests without ICU on the link path. `forbid` cannot be overridden by an inner
`allow`, which is the property that makes it worth having, and carving an
exception into it for one module would spend that property to save a crate.
`lm-collate` reached the same conclusion one layer down, and `lm-secrets` from
the other direction.

The stated cost was that the store then **cannot** enforce
`sender_sort_key == ICU(sender_display)`. This crate is what was promised in
exchange.

## The three invariants

Every one of them fails **silently** in the product, which is why this crate
ships a checker and a perturbation harness rather than only tests.

1. **`messages.sender_sort_key_<active> == ICU(sender_display)`.** Needs ICU, so
   it cannot be a SQL constraint.
2. **`message_mailboxes` agrees with its parent row** — both key slots, the
   display name, and the date. `message_mailboxes` is the list-query table and a
   pure denormalisation of `messages`; a drifted copy orders the list
   differently depending on whether a mailbox filter is applied.
3. **Ingest writes the slot `collation_state.active_key` names.** A key in the
   other slot is invisible to the ordering.

`verify` returns *every* violation rather than the first: a drifted
denormalisation and a missing key have different causes, and stopping at the
first hides the second behind it.

⚠️ **A membership row written the obvious way** — `INSERT INTO message_mailboxes
(message_id, mailbox_id)` — inserts fine, satisfies every foreign key, and
produces a mailbox list ordered as NULL. The user reads that as **missing mail**,
not as an error. `add_to_mailbox` exists so there is a right way to do it, and
`the_obvious_wrong_membership_insert_is_caught` exists because the wrong way is
the one a future caller will reach for.

## Two things worth knowing before touching the recompute

**`insert_membership` copies both key slots from the parent, and that is not an
optimisation.** It is what makes chunking safe. A membership row added while a
recompute is filling the inactive slot gets whatever the parent currently has —
exactly what the recompute would have written — so a row inserted *behind* the
cursor is still correct. Recomputing the key there instead would produce a row
keyed under the live collation in a slot the recompute has already passed.

**The publish guard cannot fire through any reachable path, deliberately.** The
sweep repairs every state this crate can produce: `sender_display` is NOT NULL so
a message key can always be computed, and membership rows copy from a parent the
sweep has already filled. The guard is an assertion about the sweep, not a branch
the data can reach — and it is kept because the failure it prevents is silent.
`packaging/perturb-ingest.sh` **P12** removes the sweep and requires the refusal,
which is the only thing that shows `publish` calls it.

## Testing

```sh
docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
  -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
  bash -lc 'export PATH=/root/.cargo/bin:$PATH; cargo test -p lm-ingest'
```

Then the harness that decides whether those tests are worth anything — 26
deliberate breakages, each required to turn a named check red **with a specific
message**, plus a baseline:

```sh
docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
  -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
  bash packaging/perturb-ingest.sh
```

⚠️ Exit code alone is not enough and session 5 paid for that twice — see the
harness header.

## `Delivery` — why the server's facts are required parameters

`from_mime` turns a parsed `lm_mime::Message` into an [`IngestMessage`], and it
takes a `Delivery` that the caller must fill. Nothing in a message says which
account it belongs to, which mailbox it is in, when the server received it, or
whether it has been read — and each has a plausible-looking default that would be
silently wrong.

⚠️ **`date_received` is the server's clock; `date_sent` is the sender's.** Falling
back to the `Date:` header for both would let a sender choose where their mail
lands in a date-ordered list. 06 §3.2 makes one NOT NULL and the other nullable
for exactly that reason.

Same discipline as `sender_display` being NOT NULL: what cannot be inferred must
be supplied, or the type does not build.

## Deliberately not here

- **A caller.** `from_mime` is tested end to end — RFC822 bytes to an ordered
  list query — but nothing in the product calls it. There is no sync engine to
  hand it bytes and a `Delivery`; that is M1's `lm-imap`.
- **Threading.** 04 §5's JWZ algorithm is separable; `thread_id` is an input.
- **Idempotency / upsert.** `ingest` inserts. Re-sync seeing the same message is
  the sync engine's problem, and it needs `message_remote_ids` semantics that
  only exist once there is a sync engine.
- **A tuned `DEFAULT_CHUNK_ROWS`.** 10,000 is a default. The measurement behind
  the design is the *shape* — 215 ms exclusive window against 1311 ms for one
  transaction — not this constant.
