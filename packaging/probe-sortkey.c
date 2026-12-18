/* Does an ICU SORT KEY order rows the way the UI's comparator does?
 *
 * This is the premise of moving sender ordering into SQL by way of a
 * precomputed byte-comparable key column (03 §5 virtualises to ~30 DOM rows
 * over 200k, so a JS comparator cannot order a paged query; 06 §3 has no sender
 * sort key and no index for one). The key column is only worth having if its
 * BYTE order is the same order `Intl.Collator` produces in the webview —
 * otherwise the list reorders when it pages, which is worse than not sorting.
 *
 * Three links in that chain, and only the third is new:
 *
 *   1. webview `Intl.Collator`  ==  bundled ICU `ucol_strcoll`
 *      Already established: the literal order in `behaviour.ts` is derived from
 *      `probe-collate.c` and asserted in the webview on all nine images.
 *   2. `ucol_getSortKey` byte order  ==  `ucol_strcoll` order
 *      ICU documents this. MEASURED HERE, because "documented" is what Findings
 *      12 and 14 both were.
 *   3. the tie behaviour, which decides the SQL `ORDER BY` clause.
 *
 * Linked against the ICU that is actually BUNDLED in the AppDir, not the host's
 * — same as probe-collate.c, and for the same reason. Build and run it in the
 * pinned container, from the repo root, with a built AppDir:
 *
 *   docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 bash -c '
 *     L=/work/dist/Lm-mail.AppDir/usr/lib
 *     gcc -o /tmp/sk packaging/probe-sortkey.c \
 *         -L"$L" -licui18n -licuuc -licudata -Wl,-rpath,"$L"
 *     /tmp/sk'
 *
 * ⚠️ Every collator here is opened by EXPLICIT locale. Nothing in this file
 * reads the environment, deliberately: ICU's default and the webview's default
 * are derived differently (Finding 15), so a probe that used the default would
 * be measuring the disagreement rather than the sort keys. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unicode/ucol.h>
#include <unicode/ustring.h>
#include <unicode/uvernum.h>

#define MAXN 32
#define KEYCAP 256

static UCollator *g_coll;

static void to_u(const char *s, UChar *out, int cap) {
  UErrorCode e = U_ZERO_ERROR;
  u_strFromUTF8(out, cap, NULL, s, -1, &e);
}

/* The UI comparator, exactly: ICU first, codepoint order as the tiebreak.
 * `compareText` in lib/collate.ts does the same, and the tiebreak is not
 * decoration — canonically equivalent strings compare 0 at every strength, so
 * without it two senders differing only in normalisation swap between renders. */
static int cmp_strcoll(const void *pa, const void *pb) {
  const char *a = *(const char *const *)pa, *b = *(const char *const *)pb;
  UChar ua[128], ub[128];
  to_u(a, ua, 128);
  to_u(b, ub, 128);
  int r = (int)ucol_strcoll(g_coll, ua, -1, ub, -1);
  return r ? r : strcmp(a, b);
}

/* The candidate: memcmp of precomputed keys, with the same tiebreak. In SQL
 * this is `ORDER BY sender_sort_key, sender_name` — SQLite's BINARY collation
 * on UTF-8 text IS codepoint order, so the tiebreak needs no custom collation. */
static int cmp_sortkey(const void *pa, const void *pb) {
  const char *a = *(const char *const *)pa, *b = *(const char *const *)pb;
  UChar ua[128], ub[128];
  uint8_t ka[KEYCAP], kb[KEYCAP];
  to_u(a, ua, 128);
  to_u(b, ub, 128);
  int la = ucol_getSortKey(g_coll, ua, -1, ka, KEYCAP);
  int lb = ucol_getSortKey(g_coll, ub, -1, kb, KEYCAP);
  /* Keys are NUL-terminated and comparable with memcmp over the shorter length,
   * then by length — which is what strcmp on the bytes already does, since a
   * key never contains an interior 0. */
  (void)la;
  (void)lb;
  int r = strcmp((char *)ka, (char *)kb);
  return r ? r : strcmp(a, b);
}

static void join(char **v, int n, char *out, size_t cap) {
  out[0] = 0;
  for (int i = 0; i < n; i++) {
    if (i) strncat(out, ",", cap - strlen(out) - 1);
    strncat(out, v[i], cap - strlen(out) - 1);
  }
}

/* The fixture. The first eight are the ones `behaviour.ts` pins in the webview,
 * so the `en` row can be compared against that literal. `isim`/`ısı` are here
 * to give the Turkish row something to disagree about: root orders `i` before
 * dotless `ı`, Turkish does the reverse. Without a discriminating pair a
 * tailored locale that silently fell back to root would look identical to one
 * that worked — which is the same trap as nine images all reporting `absent`. */
static char *g_names[] = {"Ökonom", "Zoe",  "Ana", "Ærik", "Émile",
                          "Ivan",   "zoe",  "Łukasz", "isim", "ısı"};
static const int g_n = 10;

static int check_locale(const char *loc, const char *expect_or_null,
                        const char *root_order) {
  UErrorCode e = U_ZERO_ERROR;
  g_coll = ucol_open(loc, &e);
  if (U_FAILURE(e)) {
    printf("  %-6s COLLATOR FAILED (%s)\n", loc, u_errorName(e));
    return 1;
  }

  int n = g_n;
  char *a[MAXN], *b[MAXN];
  memcpy(a, g_names, sizeof(g_names));
  memcpy(b, g_names, sizeof(g_names));

  qsort(a, n, sizeof(char *), cmp_strcoll);
  qsort(b, n, sizeof(char *), cmp_sortkey);

  char sa[512], sb[512];
  join(a, n, sa, sizeof sa);
  join(b, n, sb, sizeof sb);

  int bad = 0;
  if (strcmp(sa, sb) != 0) {
    printf("  %-6s ✗ SORT KEY ORDER DIFFERS FROM strcoll\n", loc);
    printf("           strcoll : %s\n", sa);
    printf("           sortkey : %s\n", sb);
    bad = 1;
  } else {
    /* Whether this fixture can SEE this locale's tailoring is data, not an
     * assumption. A row that matches root proves the key tracks the collator;
     * it does NOT prove the tailoring was applied, because there is nothing in
     * the fixture for it to change. Saying so is the difference between a
     * measurement and a comforting one. */
    const char *tail = root_order && strcmp(sb, root_order) == 0
                           ? "  (same as root — fixture does not discriminate)"
                           : "";
    printf("  %-6s ✓ %s%s\n", loc, sb, tail);
  }

  /* The literal the webview asserts, cross-checked from the other instrument.
   * A match here is the whole chain closing: Intl.Collator == strcoll ==
   * sort-key bytes, on the same data, for the locale the self-test pins. */
  if (expect_or_null) {
    if (strcmp(sb, expect_or_null) != 0) {
      printf("           ✗ does NOT match the order behaviour.ts asserts\n");
      printf("             want: %s\n", expect_or_null);
      bad = 1;
    } else {
      printf("           ✓ identical to the literal behaviour.ts asserts in the webview\n");
    }
  }

  ucol_close(g_coll);
  return bad;
}

/* Key sizes decide the storage cost of the column, which is a schema question
 * and therefore has to be a number rather than an impression. */
static void report_sizes(const char *loc) {
  UErrorCode e = U_ZERO_ERROR;
  UCollator *c = ucol_open(loc, &e);
  if (U_FAILURE(e)) return;
  const char *samples[] = {"Ana", "Alex Rivera", "Łukasz Śmigiel",
                           "billing@example.com",
                           "A Really Quite Long Display Name From A Mailing List"};
  printf("  bytes/key (%s):\n", loc);
  for (unsigned i = 0; i < sizeof samples / sizeof *samples; i++) {
    UChar u[128];
    uint8_t k[KEYCAP];
    to_u(samples[i], u, 128);
    int len = ucol_getSortKey(c, u, -1, k, KEYCAP);
    printf("    %3d for %2d source bytes  %s\n", len, (int)strlen(samples[i]),
           samples[i]);
  }
  ucol_close(c);
}

/* The tie case, which decides the ORDER BY clause rather than the column. */
static int report_ties(const char *loc) {
  UErrorCode e = U_ZERO_ERROR;
  UCollator *c = ucol_open(loc, &e);
  if (U_FAILURE(e)) return 1;
  const char *x = "\xc3\xa9lise";        /* élise, NFC  */
  const char *y = "e\xcc\x81lise";       /* élise, NFD  */
  UChar ux[64], uy[64];
  uint8_t kx[KEYCAP], ky[KEYCAP];
  to_u(x, ux, 64);
  to_u(y, uy, 64);
  ucol_getSortKey(c, ux, -1, kx, KEYCAP);
  ucol_getSortKey(c, uy, -1, ky, KEYCAP);
  int same = strcmp((char *)kx, (char *)ky) == 0;
  printf("  canonically equivalent NFC/NFD pair: sort keys %s\n",
         same ? "EQUAL — the tiebreak must come from SQL" : "differ");
  ucol_close(c);
  /* Equal is the CORRECT answer and the one the ORDER BY has to account for.
   * If they ever differ, the key has become normalisation-sensitive and the
   * column would reorder on a resave. */
  return same ? 0 : 1;
}

/* The eight-name subset `behaviour.ts` pins, ordered by SORT KEY under `en`.
 * Kept separate from the rows above because the fixture there carries two extra
 * Turkish names — comparing a ten-name order against an eight-name literal
 * would fail for a reason that has nothing to do with sort keys. */
static int check_webview_literal(void) {
  UErrorCode e = U_ZERO_ERROR;
  g_coll = ucol_open("en", &e);
  char *v[] = {"Ökonom", "Zoe", "Ana", "Ærik", "Émile", "Ivan", "zoe", "Łukasz"};
  qsort(v, 8, sizeof(char *), cmp_sortkey);
  char got[512];
  join(v, 8, got, sizeof got);
  const char *want = "Ærik,Ana,Émile,Ivan,Łukasz,Ökonom,zoe,Zoe";
  ucol_close(g_coll);
  if (strcmp(got, want) != 0) {
    printf("  ✗ sort keys order it as   %s\n", got);
    printf("    the webview asserts     %s\n", want);
    return 1;
  }
  printf("  ✓ %s\n", got);
  printf("    identical — Intl.Collator == ucol_strcoll == sort-key bytes\n");
  return 0;
}

int main(void) {
  printf("ICU %s (collation data version is part of the invalidation key)\n\n",
         U_ICU_VERSION);

  printf("Does sort-key byte order equal strcoll order?\n");
  int bad = 0;
  /* `en` carries the literal the self-test asserts in the webview. The others
   * are the tailorings that actually disagree with root — a probe that only
   * ran `en` could not tell a working key from one that ignores tailoring. */
  /* Root first, so every other row can say whether this fixture is capable of
   * showing that locale's tailoring at all. */
  UErrorCode re = U_ZERO_ERROR;
  g_coll = ucol_open("root", &re);
  char *r[MAXN];
  memcpy(r, g_names, sizeof(g_names));
  qsort(r, g_n, sizeof(char *), cmp_strcoll);
  char root_order[512];
  join(r, g_n, root_order, sizeof root_order);
  ucol_close(g_coll);
  printf("  %-6s   %s\n", "root", root_order);

  bad |= check_locale("en", NULL, root_order);
  bad |= check_locale("pl", NULL, root_order);
  bad |= check_locale("sv", NULL, root_order);
  bad |= check_locale("da", NULL, root_order);
  bad |= check_locale("de", NULL, root_order);
  bad |= check_locale("tr", NULL, root_order);

  printf("\nThe literal `behaviour.ts` asserts in the webview, from this instrument\n");
  bad |= check_webview_literal();

  printf("\nStorage\n");
  report_sizes("en");
  report_sizes("pl");

  printf("\nTies\n");
  bad |= report_ties("en");

  printf("\n%s\n", bad ? "FAILED — see rows marked ✗" : "all rows as required");
  return bad ? 1 : 0;
}
