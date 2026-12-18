/* Derives the literal collation orders the self-test checks assert.
 *
 * Linked against the ICU that is actually BUNDLED in the AppDir, not the host's,
 * so the answer is the one the shipped WebKit has access to. A probe, not a
 * gate: the matrix is still the authority. It exists so the expected orders in
 * `apps/ui-next/src/selftest/behaviour.ts` are MEASURED rather than reasoned
 * about — the previous generation of that check guessed its expected order and
 * was wrong, and so was this author's guess at the case ordering.
 *
 * Build and run it in the pinned container, which already has ICU 70 headers
 * matching the bundled libraries (from the repo root, with a built AppDir):
 *
 *   docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 bash -c '
 *     L=/work/dist/Lm-mail.AppDir/usr/lib
 *     gcc -o /tmp/probe packaging/probe-collate.c \
 *         -L"$L" -licui18n -licuuc -licudata -Wl,-rpath,"$L"
 *     LANG=en_US.UTF-8 /tmp/probe'
 *
 * ⚠️ It is authoritative for WHAT A GIVEN LOCALE ORDERS, and NOT for which
 * locale the app ends up using. ICU's `uloc_getDefault` reads the POSIX
 * environment; WebKitGTK feeds JSC from GLib's language list instead, and the
 * two disagree for an unset `LANG` (`en_US_POSIX` here, `en-US` in the
 * webview). Reading the default-locale rows across to the UI is a mistake this
 * file has already caused once — see Finding 15. For the app's own resolution,
 * use `packaging/collate-locale-matrix.sh`. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unicode/ucol.h>
#include <unicode/ustring.h>
#include <unicode/uloc.h>

static UCollator *g_coll;

static int cmp(const void *pa, const void *pb) {
  const char *a = *(const char *const *)pa, *b = *(const char *const *)pb;
  UChar ua[128], ub[128];
  UErrorCode e = U_ZERO_ERROR;
  u_strFromUTF8(ua, 128, NULL, a, -1, &e);
  u_strFromUTF8(ub, 128, NULL, b, -1, &e);
  int r = (int)ucol_strcoll(g_coll, ua, -1, ub, -1);
  if (r) return r;
  return strcmp(a, b); /* the codepoint tiebreak, mirroring compareText */
}

static void run(const char *loc, const char *const *in, int n) {
  UErrorCode e = U_ZERO_ERROR;
  /* NULL means "the default locale", which is the whole point of option (c).
   * The first draft passed the string "(default)", which ICU parsed as an
   * unknown locale and silently resolved to root — so the rows that were
   * supposed to measure locale-following were measuring nothing. */
  g_coll = ucol_open(strcmp(loc, "(default)") == 0 ? NULL : loc, &e);
  if (U_FAILURE(e)) { printf("%-14s OPEN FAILED %s\n", loc, u_errorName(e)); return; }
  const char *valid = ucol_getLocaleByType(g_coll, ULOC_VALID_LOCALE, &e);
  const char *actual = ucol_getLocaleByType(g_coll, ULOC_ACTUAL_LOCALE, &e);
  const char *v[64];
  memcpy(v, in, sizeof(char *) * n);
  qsort(v, n, sizeof(char *), cmp);
  printf("%-14s valid=%-10s actual=%-10s  ", loc, valid ? valid : "?", actual ? actual : "?");
  for (int i = 0; i < n; i++) printf("%s%s", v[i], i + 1 < n ? "," : "\n");
  ucol_close(g_coll);
}

int main(void) {
  static const char *names[] = {"Ökonom", "Zoe", "Ana", "Ærik", "Émile",
                                "Ivan",   "zoe", "Łukasz"};
  static const char *mixed[] = {"Дмитрий", "Ана", "Zoe", "田中", "Ürgen"};
  /* Discriminating: root treats ł as primary-equal to l, so it orders by the
   * SECOND letter (Łaski < Lysy). Polish puts Ł after all of L (Lysy < Łaski).
   * The first sample (Lubin/Łukasz/Lis/Mazur) gave the same answer under both
   * and would have "passed" while proving nothing. */
  static const char *pl[] = {"Lysy", "Łaski", "Mazur", "Lis"};
  static const char *sv[] = {"Ökonom", "Zoe", "Ana", "Ärik"};
  static const char *cases[] = {"alex", "Alex", "ALEX"};
  static const char *folds[] = {"Straße", "strasse", "Strasse"};

  printf("== default locale: %s ==\n", uloc_getDefault());
  const char *locs[] = {NULL, "en", "en_US", "en_US_POSIX", "root", "pl", "sv", "ja", "de", "da"};
  for (unsigned i = 0; i < sizeof(locs) / sizeof(*locs); i++)
    run(locs[i] ? locs[i] : "(default)", names, 8);
  printf("\n== mixed scripts ==\n");
  for (unsigned i = 0; i < sizeof(locs) / sizeof(*locs); i++)
    run(locs[i] ? locs[i] : "(default)", mixed, 5);
  printf("\n== polish tailoring (L/Ł) ==\n");
  run("en", pl, 4); run("pl", pl, 4);
  printf("\n== swedish tailoring (Ö last, Ä) ==\n");
  run("en", sv, 4); run("sv", sv, 4);
  printf("\n== case order ==\n");
  run("en", cases, 3);
  printf("\n== eszett ==\n");
  run("en", folds, 3); run("de", folds, 3);
  return 0;
}
