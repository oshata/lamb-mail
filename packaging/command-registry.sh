#!/usr/bin/env bash
# covers: crates/lm-app apps/ui-next/src
# ⚠ `crates/lm-app`, not `crates/lm-app/src`, for two reasons: the staleness
# table prints the BASENAME of each covered path, so two paths ending in
# `src` displayed as "src,src" and told a reader nothing; and a superset is
# the safe direction — it can only ask for more re-runs, never fewer.
#
# Every IPC command is DEFINED, REGISTERED and CALLED — all three, or named.
#
#   bash packaging/command-registry.sh
#   bash packaging/command-registry.sh <rust-src-dir> <webview-src-dir>   # a fixture
#
# Run it on the HOST. ⚠ It reads source and runs no cargo, no docker and no
# container, so like `verdict-selftest` it classifies by `harness-staleness`'s
# last-resort header rule rather than by a mechanism it does not use.
#
# # ❗❗ WHY THIS EXISTS
#
# A `#[tauri::command]` can fail in three directions and the compiler catches
# only one of them:
#
#   * DEFINED but not REGISTERED — dead Rust. Harmless, and invisible.
#   * REGISTERED but not DEFINED — a build error. The compiler has this one.
#   * REGISTERED and not CALLED — **reachable attack surface.** The webview can
#     invoke it; nothing in the product does. This is the one that matters, and
#     nothing was watching it.
#
# On 2026-09-09 that third case was real: `queue_submission` and
# `queue_flag_change` sat registered and uncalled for two sessions, the first
# of them able to queue an arbitrary RFC 5322 message with arbitrary envelope
# recipients on any account — in an app that renders hostile HTML mail. They
# were found by reading a HANDOFF entry, not by a check.
#
# ⚠ `tripwires.sh` guards five commands with `exact` linkage counts, one per
# incident that earned it. That is five of thirty, and the counts are per-command
# by necessity — `mark_message_read` ships THREE occurrences because its failure
# path names itself in an `eprintln!`. A whole-registry rule cannot be expressed
# that way, which is why this is a source-level harness and not a tripwire.
#
# # ⚠⚠ WHAT "CALLED" MEANS HERE, AND WHY IT IS NOT THE OBVIOUS TEST
#
# A call-shaped search — `invoke("name"` — is WRONG, and this file exists partly
# to record why. `store.ts` dispatches two commands through a ternary:
#
#     invoke(grouped ? "list_threads" : "list_messages", { … })
#
# so a call-shaped regex reports both as uncalled. Measured on 2026-09-09: it
# produced exactly two false positives, and `list_threads` has a PASSING
# `exact 2` tripwire, which is what showed the regex was wrong rather than the
# code. ❗ On a different day that is how a live command gets deleted.
#
# So the test is: the command name appears as a QUOTED STRING LITERAL in the
# webview source, on a line that is not a comment. Quoting is what separates it
# from prose — `types.ts` discusses `list_threads` in backticks and must not
# count — and dropping comment lines stops a commented-out call from vouching
# for a command nobody invokes.
#
# ⚠ This is a LINKAGE check, not a reachability proof. A quoted literal on a
# live line is evidence the UI names the command; it does not prove the branch
# runs. Layer 6 and the `Send`-was-a-span defect are both cases where naming and
# running came apart, and both needed a rig, not a grep.
set -uo pipefail
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 2

# ⚠⚠ `--prove` builds synthetic trees in a temp dir and requires each check to
# go RED against a tree that breaks it. It is at the BOTTOM of this file; see
# the note there for why a green registry report is worth nothing without it.
if [ "${1:-}" = "--prove" ]; then PROVE=1; shift; else PROVE=0; fi

RUST_SRC="${1:-crates/lm-app/src}"
WEB_SRC="${2:-apps/ui-next/src}"

[ -d "$RUST_SRC" ] || { echo "REFUSING: no Rust source at $RUST_SRC" >&2; exit 2; }
[ -d "$WEB_SRC" ]  || { echo "REFUSING: no webview source at $WEB_SRC" >&2; exit 2; }

pass=0; fail=0

# ── the three lists ─────────────────────────────────────────────────────────
# ⚠⚠ THE **FIRST** `fn` AFTER EACH ATTRIBUTE, AND ONLY THAT ONE. The obvious
# spelling — `grep -A3 '#[tauri::command]' | grep -oE 'fn \w+'` — takes every
# `fn` in the three-line window, so a command declared immediately before any
# other function captures that function too. On the real tree the next `fn` is
# always another command or far away, so it read correctly; in a fixture where
# the last command is followed by `fn main()` it reported `main` as a command.
# ❗ Found by the C0 proving row, which is the second bug in this file that
# hid behind the real tree's shape rather than behind the logic.
# ⚠ A window at all, rather than the next line, because the attribute and the
# `fn` can be separated by `pub`, by `async`, or by a second attribute.
defined=$(find "$RUST_SRC" -name '*.rs' -print0 | xargs -0 -r awk '
  /^#\[tauri::command\]/ { want = 3; next }
  want > 0 {
    if (match($0, /\<fn [a-z_][a-z0-9_]*/)) {
      print substr($0, RSTART + 3, RLENGTH - 3); want = 0
    } else want--
  }' | sort -u)

# ⚠ The registration block, delimited rather than pattern-matched per line: the
# list is one item per line today, and a future `generate_handler![a, b]` on one
# line would silently register two commands this could only see as one.
# ⚠⚠ THE FILE FIRST, THEN THE LINE NUMBER **FROM THAT ONE FILE**. Written the
# other way round it read `grep -n … "$RUST_SRC"/*.rs | cut -d: -f2`, which is
# wrong in a way that HIDES on the real tree: with several files in the glob
# grep prefixes each hit with `file:line:`, so field 2 is the line number — but
# with a SINGLE matching file grep prints no filename, field 2 becomes part of
# the source line, and awk then dumps the whole file into the registered list.
# ❗ Found by the C0 proving row, whose fixture has exactly one .rs file. The
# real tree has twenty-four, so this would have worked here for ever and failed
# the first time anybody pointed it at a smaller subject.
handler_file=$(grep -ln 'generate_handler!\[' "$RUST_SRC"/*.rs | head -1)
[ -n "$handler_file" ] || { echo "REFUSING: no generate_handler! in $RUST_SRC" >&2; exit 2; }
start=$(grep -n 'generate_handler!\[' "$handler_file" | head -1 | cut -d: -f1)
registered=$(awk -v s="$start" 'NR>s { if ($0 ~ /^[[:space:]]*\]\)/) exit; print }' "$handler_file" \
             | sed 's://.*::' | grep -oE '[a-z_][a-z0-9_]*' | sort -u)

n_def=$(printf '%s\n' "$defined"    | grep -c .)
n_reg=$(printf '%s\n' "$registered" | grep -c .)

# ⚠⚠ REFUSE ON AN EMPTY READING. Both lists feeding an emptiness check would
# make every comparison below vacuously true — the same hazard `tripwires.sh`
# guards with `TOTAL < 1000` and `lib/baseline.sh` with "RAN NO TESTS". A
# registry harness that found no registry must not report a clean registry.
if [ "$n_def" -eq 0 ] || [ "$n_reg" -eq 0 ]; then
  echo "REFUSING: read $n_def defined and $n_reg registered commands from" >&2
  echo "  $RUST_SRC — the instrument is broken, not the registry." >&2
  exit 2
fi

echo "command registry: $n_def defined, $n_reg registered, webview $WEB_SRC"
echo
echo "| Check | Result |"
echo "| --- | --- |"

report() { # report <label> <ok?> <detail>
  if [ "$2" = 1 ]; then
    echo "| $1 | ✓ $3 |"; pass=$((pass+1))
  else
    echo "| $1 | **✗ $3** |"; fail=$((fail+1))
  fi
}

# ── 1. defined but not registered — dead Rust, and the compiler is silent ────
orphans=$(comm -23 <(printf '%s\n' "$defined") <(printf '%s\n' "$registered") | tr '\n' ' ' | sed 's/ *$//')
if [ -z "$orphans" ]; then
  report "every defined command is registered" 1 "$n_def of $n_def"
else
  report "every defined command is registered" 0 "unreachable from the webview: $orphans"
fi

# ── 2. registered but not defined — normally a build error, but the list can
#      also be read wrongly by THIS script, and that must not read as clean ───
ghosts=$(comm -13 <(printf '%s\n' "$defined") <(printf '%s\n' "$registered") | tr '\n' ' ' | sed 's/ *$//')
if [ -z "$ghosts" ]; then
  report "every registered command is defined" 1 "$n_reg of $n_reg"
else
  report "every registered command is defined" 0 "no such command: $ghosts"
fi

# ── 3. registered and never called — the one that matters ───────────────────
uncalled=""
for c in $registered; do
  # ⚠ Quoted literal, on a non-comment line. See the header for why this is not
  # a call-shaped search.
  n=$(grep -rhE "[\"']$c[\"']" "$WEB_SRC" 2>/dev/null \
      | grep -vcE '^[[:space:]]*(//|\*|/\*)' || true)
  [ "${n:-0}" -eq 0 ] && uncalled="$uncalled $c"
done
uncalled=$(echo "$uncalled" | sed 's/^ *//')
if [ -z "$uncalled" ]; then
  report "every registered command has a caller" 1 "$n_reg of $n_reg"
else
  # ❗ Named, not counted. "3 uncalled" sends the reader to find out which.
  report "every registered command has a caller" 0 "reachable from the webview with no caller: $uncalled"
fi

if [ "$PROVE" = 0 ]; then
  echo
  echo "**$pass passed / $fail failed.**"
  [ "$fail" -eq 0 ] || exit 1
  exit 0
fi

# ── the rows that watch the checker ─────────────────────────────────────────
#
# ⚠⚠ THE REPORT ABOVE IS GREEN AND THAT IS WORTH NOTHING ON ITS OWN. Every
# check here is an ABSENCE test — "no orphans", "no ghosts", "nothing uncalled"
# — and an absence test is the easiest kind to satisfy by accident: a grep that
# matches nothing, a list read as empty, a loop that never runs. This estate has
# two entries from one day about checks that passed for a reason that was not
# the reason claimed.
#
# ❗ So each row below builds a SYNTHETIC tree that breaks one thing and
# requires the checker to say so. Temp dirs only — the repo is never written to.
prove_row() { # prove_row <id> <desc> <fixture-fn> <must-fail?> <substring>
  local id="$1" desc="$2" fixture="$3" must_fail="$4" want="$5"
  local dir out rc=0
  dir=$(mktemp -d "${TMPDIR:-/tmp}/lm-cmdreg.XXXXXX")
  "$fixture" "$dir"
  out=$(bash "$0" "$dir/rust" "$dir/web" 2>&1) || rc=$?
  rm -rf "$dir"

  local verdict
  if [ "$must_fail" = yes ] && [ "$rc" -eq 0 ]; then
    verdict="**✗ THE CHECKER STAYED GREEN** against a tree that breaks it"
    fail=$((fail+1))
  elif [ "$must_fail" = no ] && [ "$rc" -ne 0 ]; then
    verdict="**✗ FALSE POSITIVE** — rc $rc on a tree that is fine: $(grep -oE '\*\*✗[^|]*' <<<"$out" | head -1)"
    fail=$((fail+1))
  elif [ -n "$want" ] && ! grep -qF -- "$want" <<<"$out"; then
    verdict="**✗ RIGHT VERDICT, WRONG CHECK** — no \"$want\""
    fail=$((fail+1))
  else
    verdict="✓"
    pass=$((pass+1))
  fi
  echo "| $id — $desc | $verdict |"
}

# ⚠ Every fixture writes the SAME shape as the real tree: an attribute, an async
# fn, and a delimited generate_handler! block. A fixture that differed would
# test a parser this script does not have.
fx_base() {
  local d="$1" reg="$2" web="$3"
  mkdir -p "$d/rust" "$d/web"
  cat > "$d/rust/main.rs" <<RS
#[tauri::command]
async fn alpha() {}
#[tauri::command]
async fn beta() {}
fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
$reg
        ])
}
RS
  printf '%s\n' "$web" > "$d/web/app.ts"
}

fx_clean()      { fx_base "$1" '            alpha,
            beta' 'invoke("alpha"); invoke("beta");'; }
fx_unregistered(){ fx_base "$1" '            alpha' 'invoke("alpha");'; }
fx_ghost()      { fx_base "$1" '            alpha,
            beta,
            gamma' 'invoke("alpha"); invoke("beta"); invoke("gamma");'; }
fx_uncalled()   { fx_base "$1" '            alpha,
            beta' 'invoke("alpha");'; }
fx_comment()    { fx_base "$1" '            alpha,
            beta' 'invoke("alpha");
// invoke("beta");'; }
fx_prose()      { fx_base "$1" '            alpha,
            beta' 'invoke("alpha");
/* the `beta` command is documented here but never invoked */'; }
fx_ternary()    { fx_base "$1" '            alpha,
            beta' 'invoke(grouped ? "alpha" : "beta", {});'; }

echo
echo "| Proving row | Result |"
echo "| --- | --- |"

# ⚠ The control. Without it every row below could be passing because the
# checker refuses every tree it is handed, which would look identical.
prove_row C0 "a clean fixture reports clean" fx_clean no ""

prove_row C1 "a defined command that is not registered" fx_unregistered yes \
  "unreachable from the webview: beta"
prove_row C2 "a registered command that is not defined" fx_ghost yes \
  "no such command: gamma"
prove_row C3 "a registered command nobody calls" fx_uncalled yes \
  "no caller: beta"

# ⚠⚠ The two ways prose can vouch for a command that is never invoked. Both
# were real risks in the rule this file chose: `types.ts` discusses commands in
# backticks, and a commented-out call is a call that does not happen.
prove_row C4 "a commented-out call does not count" fx_comment yes \
  "no caller: beta"
prove_row C5 "a command named only in prose does not count" fx_prose yes \
  "no caller: beta"

# ❗❗ THE ROW THIS FILE WAS PARTLY WRITTEN FOR. A call-shaped search reports
# both ternary branches as uncalled — measured against the real tree, where it
# produced exactly two false positives. If this row ever goes red, someone has
# "tidied" the caller test into the obvious one.
prove_row C6 "a ternary dispatch counts as a call" fx_ternary no ""

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
