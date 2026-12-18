# `lm-collate` — the ordering rule

Byte-comparable ICU sort keys, so that ordering can happen in a SQL query and
still match what the user sees.

## Why it exists

[03 §5](../../docs/03-ui-spec.md#5-message-list) virtualises the message list to
~30 DOM rows over a 200k-row mailbox. Ordering therefore has to happen in the
query, and a JS comparator cannot order a paged query —
`MessageList.tsx` currently sorts the whole array, which is correct on a fixture
and impossible on a mailbox.

The answer is a precomputed key whose **byte order** is the order the UI shows.
That is only worth having if it genuinely agrees with `Intl.Collator` in the
webview, and it does — because it is *the same library and the same CLDR data*.
`libicui18n`, `libicuuc` and the 29 MB `libicudata` are already in the AppDir
because WebKit needs them, so this costs no bundle weight.

Measured rather than assumed:
[sender-sort-key-2026-08-13.md](../../docs/spike/sender-sort-key-2026-08-13.md).
The chain is `Intl.Collator` == `ucol_strcoll` == sort-key bytes, and the
eight-name literal `behaviour.ts` asserts in the webview on all nine matrix
images is asserted here too, in Rust, against the same string.

## Why it is a separate crate

ICU is a C library, so binding it needs `unsafe`. `lm-store` is
`#![forbid(unsafe_code)]` and stays that way: `forbid` cannot be overridden by
an inner `allow`, which is exactly the property that makes it worth having, and
carving an exception into it for one module would spend that property to save a
crate. So the `unsafe` lives here — no dependencies, four foreign functions, a
safe surface of two types.

## Three things a caller must know

**Pass the locale in; never let this crate derive one.** ICU's `uloc_getDefault`
reads the POSIX environment and WebKitGTK feeds JSC from GLib's language list,
and the two disagree when `LANG` is unset ([Finding 15](../../docs/spike/README.md)).
A key built against ICU's default would order by one rule while the UI displayed
another. `Collator::open("")` is refused for this reason rather than passed
through.

**Keys are not stable across ICU versions.** A CLDR update can reorder them and
nothing in the stored bytes announces it, so anything that persists a key must
persist `icu_version()` beside it. The invalidation key is
`(locale, ICU version)`, not locale alone.

**The key is not a total order, and must not be.** Canonically equivalent names
— `élise` in NFC and NFD — are equal at every collation strength and share a
key. The tiebreak belongs in the `ORDER BY`, where SQLite's `BINARY` on the
UTF-8 text supplies codepoint order and matches `compareText`'s fallback in the
UI:

```sql
ORDER BY sender_sort_key, sender_name
```

## The symbol-version problem

ICU renames every exported symbol with its major version: `ucol_open` is
exported as `ucol_open_70`. A Rust `extern` block therefore cannot name an ICU
function without naming a version, and hard-coding one would compile here and
fail confusingly elsewhere. `build.rs` **detects** the version (pkg-config,
falling back to `uvernum.h`) and **generates** the `extern` block. A host with a
different ICU fails at build time saying so, rather than mislinking.

## Testing

```sh
docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 cargo test -p lm-collate
docker run --rm --network host -v "$PWD:/work" -w /work \
  lm-mail/build-base:22.04 bash packaging/perturb-sortkey.sh
```

7 tests, and **5/5 perturbations red**. This crate needs the perturbation
harness more than most: its whole job is to agree with something in another
language, in another process, that the Rust suite cannot see, and the agreement
is pinned by one duplicated string literal. A duplicated literal is exactly the
kind of check that rots into decoration.

Two of the tests exist because the first version of them was wrong:
`sort_key("")` is `[1, 1]` and not empty (ICU emits the level separators
regardless), and three of the six locales in the C probe cannot see their own
tailoring on that fixture — so the Rust test asserts `sv`, `da` and `tr`, which
can.
