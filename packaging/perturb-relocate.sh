#!/usr/bin/env bash
# Perturbation harness for ADR-0008's relocation — `lm-relocate`.
#
# Break the thing deliberately, run the check that is supposed to be watching
# it, and require that check to go RED. A check that stays green against broken
# code is not a check.
#
# WHY THIS CODE IN PARTICULAR. It decides **which binary the user executes**, and
# almost everything it can get wrong is quiet:
#
#   * a truncated exec path names a SHORTER directory, which somebody else may
#     be able to create — ADR-0008 calls this a security bug and not a cosmetic
#     one;
#   * the helpers one level too shallow gives a blank window, a self-test
#     timeout, no loader error, and `ldd` still reporting every library
#     resolved;
#   * a stale cache is an old engine under new application code;
#   * a permissions check that runs on only one of two paths passes its unit
#     test — which is not hypothetical, it is what `relocate-live.sh` row 4
#     caught in this crate.
#
# ⚠️ EXIT CODE ALONE IS NOT ENOUGH. Session 5 paid for that twice: two of eight
# perturbations in `perturb-probes.sh` died for unrelated reasons and both
# exited non-zero. Every row here requires `0 passed; 1 failed` — proving the
# crate still COMPILED and the named test RAN and FAILED — and a specific
# message from the assertion that was supposed to fire.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-relocate.sh
#
# It edits one file in place and restores it on exit, including on Ctrl-C.
set -uo pipefail

# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — the CONTAINER half of the lock.
# This harness backs up and perturbs `crates/` in the MOUNTED tree, which is the
# hazard `harness-lock.sh` exists for, and the lock cannot be taken from in
# here: a host `flock` is invisible inside the container. So the host takes it
# and this refuses without it.
# ❗ The `docker run …` line in this file's header is therefore no longer the
# way to run it. It is left in place because it documents what the wrapper does
# — and because a stale hint that REFUSES is harmless, while a stale hint that
# still works is what put two sessions in one tree on 2026-08-28.
#     bash packaging/harness-run.sh perturb-relocate
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-relocate
export PATH=/root/.cargo/bin:$PATH

SRC=crates/lm-relocate/src/lib.rs
[ -f "$SRC" ] || { echo "FAIL: $SRC not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp "$SRC" "$BAK/lib.rs"
restore() { cp "$BAK/lib.rs" "$SRC"; }
trap 'restore; rm -rf "$BAK"' EXIT

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"
# ⚠⚠ The row scorer, adopted 2026-09-09 — see lib/verdict.sh. This file
# already required the named reason; what it gained is the ability to tell a
# HUNG run from a green one.
. "$(dirname "${BASH_SOURCE[0]}")/lib/verdict.sh"
# ⚠ ONE literal for the clock and the message that reports it.
LIMIT=300

pass=0; fail=0

# BASELINE. Without it, code broken for its own reasons makes every row below
# look like a firing control.
baseline() {
  local out
  out=$(cargo test -p lm-relocate 2>&1)
  if echo "$out" | grep -q "0 failed" && ! echo "$out" | grep -q "FAILED"; then
    local n
    n=$(echo "$out" | sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p' | awk '{t+=$1} END {print t}')
    echo "| BASE | unperturbed | — | $n passed ✓ |"
    pass=$((pass+1))
  else
    echo "| BASE | unperturbed | — | **HARNESS BUG — already red** |"
    echo "$out" | grep -E "^error|FAILED|panicked" | head -5 | sed 's/^/      /'
    fail=$((fail+1))
  fi
}

# row <id> <description> <test-filter> <expected-message> <perl-mutation>
row() {
  # ⚠ Every row, including ones that return early — this is what makes
  # "the last three rows" mean the last three rows. See lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" filter="$3" expect="$4" mut="$5"
  restore
  perl -0777 -i -pe "$mut" "$SRC"
  if cmp -s "$SRC" "$BAK/lib.rs"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$SRC"; return
  fi

  local out rc
  out=$(timeout "$LIMIT" cargo test -p lm-relocate "$filter" 2>&1)
  rc=$?
  # ⚠⚠ SCORED BY lib/verdict.sh SINCE 2026-09-09. What this file already did
  # well — requiring the named assertion's TEXT, not merely a red — is now the
  # scorer's `expect-string`. What it could not do is tell a HUNG run from a
  # green one: `timeout` prints no result line, so the old chain fell through
  # every branch to **STILL GREEN ✗** — a loud failure with the wrong cause,
  # which is the class this migration closes.
  #
  # ⚠ ONE DELIBERATE LOOSENING, STATED RATHER THAN SLIPPED IN. The old test was
  # exactly `0 passed; 1 failed` — a proxy for "the crate compiled and only the
  # named test ran", and WRONG for any filter selecting more than one test
  # (`perturb-store`'s P1 legitimately reports `6 passed, 1 failed`). The scorer
  # requires a failure AND the named text, which is the assertion this was
  # always reaching for.
  local cell
  if cell=$(perturb_verdict "$rc" "$LIMIT" RED "$out" "$expect"); then
    pass=$((pass+1))
  else
    fail=$((fail+1))
  fi
  echo "| $id | $desc | \`$filter\` | $cell |"

  # ⚠ Context for the cells a reader cannot act on without it. From the function
  # body, never a subshell — lib/integrity.sh says why.
  case "$cell" in
    *"WRONG REASON"*) echo "$out" | grep -A3 "panicked at" | head -6 | sed 's/^/      /' ;;
    *"DID NOT COMPILE"*)
      echo "$out" | grep -E "^error" | head -3 | sed 's/^/      /'
      integrity_empty_row "$SRC" ;;
    *"FILTER MATCHED NO TEST"*) integrity_empty_row "$SRC" ;;
  esac
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
baseline

# --- the exec path ---------------------------------------------------------

# ⚠ THE SECURITY PROPERTY. A shortened exec path names a shorter directory.
row P1 "an over-long path is truncated instead of refused" \
  a_root_that_does_not_fit_is_refused_rather_than_truncated \
  'called `Result::unwrap_err()` on an `Ok` value' \
  's/        if nb\.len\(\) > slot \{\n            return Err\(PatchError::SlotTooSmall \{\n                wanted: new\.to_string\(\),\n                need: nb\.len\(\),\n                slot,\n            \}\);\n        \}/        let nb = \&nb[..nb.len().min(slot)];/'

row P2 "only the FIRST occurrence of a path is patched" \
  every_occurrence_is_patched \
  'only the first libexec reference was patched' \
  's/        i = end;\n        count \+= 1;\n    \}\n    Ok\(count\)/        i = end;\n        count += 1;\n        break;\n    }\n    Ok(count)/'

# ⚠ The bundle path CONTAINS the libexec path, so order is not cosmetic.
row P3 "the shorter path is patched before the longer one" \
  the_bundle_path_is_not_corrupted_by_the_libexec_patch \
  'spliced path' \
  's/    let n_bundle = write_all\(data, RELATIVE_BUNDLE, &bundle\)\?;\n    let n_libexec = write_all\(data, RELATIVE_LIBEXEC, &helper\)\?;/    let n_libexec = write_all(data, RELATIVE_LIBEXEC, \&helper)?;\n    let n_bundle = write_all(data, RELATIVE_BUNDLE, \&bundle)?;/'

# --- the budget ------------------------------------------------------------

# The bug this crate actually had before it shipped.
row P4 "the budget counts the libexec path inside the bundle path" \
  the_budget_ignores_the_libexec_path_embedded_in_the_bundle_path \
  'the budget came from the wrong occurrence' \
  's/        if end > at \+ nb\.len\(\) \{\n            return Some\(end - at\);\n        \}/        return Some(end - at);\n        #[allow(unreachable_code)]\n        {}/'

row P5 "the looser of the two slots decides the budget" \
  the_budget_is_the_tighter_of_the_two_slots \
  'assertion' \
  's/    Some\(from_libexec\.min\(from_bundle\)\)/    Some(from_libexec.max(from_bundle))/'

row P6 "the budget is checked after the 210 MiB copy" \
  an_over_long_root_degrades_before_copying_anything \
  'expected a degradation' \
  's/    if root_str\.len\(\) > max \{/    if false \&\& root_str.len() > max {/'

# --- the layout that fails silently ----------------------------------------

# ⚠ ADR-0008: getting the helper depth wrong gives a blank window, no loader
# error, and `ldd` reporting every library resolved.
row P7 "the helpers sit one level too shallow" \
  the_helper_suffix_resolves_the_shipped_rpath_back_to_the_cache_lib_dir \
  'the helper depth no longer resolves the shipped rpath' \
  's/pub const HELPER_SUFFIX: &str = "\/w\/k";/pub const HELPER_SUFFIX: \&str = "\/w";/'

# --- the cache is executed from --------------------------------------------

row P8 "the permission check is removed" \
  a_world_writable_cache_is_refused_whether_or_not_it_is_current \
  'a widened current cache was accepted' \
  's/    if mode & 0o077 != 0 \{/    if false {/'

# ⚠ THE EXACT DEFECT relocate-live.sh row 4 caught: checking only the path that
# reuses a cache, so a squatted directory with no stamp is deleted and replaced.
#
# ⚠⚠ THIS ROW WENT **STILL GREEN ✗** ON 2026-08-31 AND THE HARNESS WAS RIGHT.
# `build` gained a second `check_permissions` at the top, ahead of the new
# `.fast` short-circuit, so deleting the ORIGINAL block no longer produced the
# defect this row names — the early check still refused the widened cache and
# the test still passed. The mutation was describing a shape the source no
# longer had.
# ❗ So the ROW moved, not the fix. It now removes BOTH checks and puts one back
# on the stamp-reuse return only, which is what "checked only on the reuse path"
# has to mean once there are two places it could be checked. ⚠ The fast path
# returns `Ok(false)` at a DEEPER indent, so the substitution below cannot
# accidentally protect it — that is the hole the row exists to open.
row P9 "permissions are checked only on the reuse path" \
  a_world_writable_cache_is_refused_whether_or_not_it_is_current \
  'a squatted cache was accepted' \
  's/        check_permissions\(root\)\?;\n// or die; s/    if root\.exists\(\) \{\n        check_permissions\(root\)\?;\n    \}\n// or die; s/            return Ok\(false\);/            check_permissions(root)?;\n            return Ok(false);/ or die'

row P10 "a symlinked cache root is followed" \
  a_symlinked_cache_root_is_refused \
  'refused for the wrong reason' \
  's/    if meta\.file_type\(\)\.is_symlink\(\) \{/    if false {/'

# --- invalidation ----------------------------------------------------------

row P11 "the stamp ignores the engine it was built from" \
  a_current_cache_is_reused_and_a_stale_one_is_rebuilt \
  'a stale cache was reused' \
  's/        lib_len,\n        lib_sum,\n        bin_len,\n        bin_sum,\n    \};/        lib_len: 0,\n        lib_sum: 0,\n        bin_len,\n        bin_sum,\n    };/'

row P12 "the checksum reads only the first chunk" \
  the_checksum_sees_a_single_changed_byte \
  'a changed byte past the first chunk was not seen' \
  's/        if n == 0 \{\n            break;\n        \}/        if n == 0 { break; }\n        if len > 0 { break; }/'

# --- the copy --------------------------------------------------------------

# ⚠ This row replaced one that was STILL GREEN. It used to neuter `copy_mode`,
# which turned out to be decoration: `fs::copy` already carries the mode, so the
# assertion passed either way and the extra call only looked like a safeguard.
# Perturbing the copy itself is what shows the check is real.
row P13 "the copy loses the execute bit" \
  building_the_cache_produces_a_runnable_layout \
  'is not executable' \
  's/    fs::copy\(from, to\)\n        \.map_err\(\|e\| Fallback::Io\(format!\("\{\} -> \{\}: \{e\}", from\.display\(\), to\.display\(\)\)\)\)\?;/    fs::write(to, fs::read(from).map_err(|e| Fallback::Io(e.to_string()))?)\n        .map_err(|e| Fallback::Io(e.to_string()))?;/'

row P14 "SONAME symlinks are resolved into copies" \
  building_the_cache_produces_a_runnable_layout \
  'assertion failed' \
  's/        \} else if ft\.is_symlink\(\) \{/        } else if false \&\& ft.is_symlink() {/'

row P15 "the AppDir's own library is patched instead of the cache's" \
  building_the_cache_produces_a_runnable_layout \
  'strings_of(&cached)' \
  's/    let dst_lib = staging\.join\("lib"\)\.join\("libwebkit2gtk-4\.1\.so\.0"\);/    let dst_lib = appdir.join("usr\/lib\/libwebkit2gtk-4.1.so.0");/'

# --- what counts as an AppDir ----------------------------------------------

row P16 "any usr/bin/ layout counts as an AppDir" \
  an_appdir_is_recognised_by_its_shape_not_by_an_environment_variable \
  'assertion' \
  's/    if !appdir\.join\("usr\/lib\/libwebkit2gtk-4\.1\.so\.0"\)\.is_file\(\) \{\n        return None;\n    \}//'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
