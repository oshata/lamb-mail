/* Sorting ONE MAILBOX by sender — the query the user actually runs.
 *
 * packaging/probe-offset.c measured the unfiltered "all mail" ordering and got
 * 4.5 ms for the deepest page of a 200k mailbox. That number does not transfer,
 * and the reason is structural rather than a matter of degree:
 *
 *   06 §3 puts the message-to-mailbox relation in a SEPARATE table
 *   (`message_mailboxes`, PK `(message_id, mailbox_id)`), because a message can
 *   be in several mailboxes — Gmail labels, JMAP mailboxIds. So "order this
 *   mailbox by sender" filters on one table and orders by a column on the
 *   other, and an index on `messages` ALONE CANNOT SERVE IT.
 *
 * Three shapes can, with different costs and different consequences for the
 * schema. This probe measures all three against the same fixture, and — the
 * control that matters most — requires them to return THE SAME ROWS IN THE SAME
 * ORDER. Three timings of three different answers would compare nothing.
 *
 *   S1  EXISTS against `message_mailboxes`. NO SCHEMA CHANGE. SQLite can walk
 *       the sender index on `messages` in order and probe the membership PK per
 *       row, which streams — but it walks the GLOBAL ordering, so reaching
 *       offset N inside a mailbox holding a fraction f of the mail means
 *       walking roughly N/f rows.
 *
 *   S2  A denormalised `mailbox_id` on `messages`, indexed
 *       `(mailbox_id, sender_sort_key, sender_display, id)`.
 *       ⚠ This BREAKS the many-to-many model — a message in two mailboxes has
 *       one row and one `mailbox_id`. It is measured as the BOUND: what a
 *       perfect index would give if the data model allowed it. It is not a
 *       candidate.
 *
 *   S3  The sort key carried INTO `message_mailboxes`, indexed
 *       `(mailbox_id, sender_sort_key, sender_display, message_id)`. Preserves
 *       the many-to-many exactly — that table already has one row per
 *       (message, mailbox). Costs the key duplicated per membership, and makes a
 *       locale recompute rewrite every membership row rather than every message.
 *
 * Build and run exactly like probe-offset.c — the bundled SQLite out of the
 * build tree, not the host's, for the reason given in that file's header:
 *
 *   docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 bash -c '
 *     L=/work/dist/Lm-mail.AppDir/usr/lib
 *     A=$(find /work/target -name libsqlite3.a -path "*release*" | head -1)
 *     gcc -O2 -o /tmp/offm packaging/probe-offset-mailbox.c "$A" \
 *         -L"$L" -licui18n -licuuc -licudata -Wl,-rpath,"$L" -lpthread -ldl -lm
 *     /tmp/offm' */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <stdint.h>
#include <unicode/ucol.h>
#include <unicode/ustring.h>
#include <unicode/uvernum.h>

typedef struct sqlite3 sqlite3;
typedef struct sqlite3_stmt sqlite3_stmt;
extern int sqlite3_open(const char *, sqlite3 **);
extern int sqlite3_close(sqlite3 *);
extern int sqlite3_exec(sqlite3 *, const char *, int (*)(void *, int, char **, char **), void *,
                        char **);
extern int sqlite3_prepare_v2(sqlite3 *, const char *, int, sqlite3_stmt **, const char **);
extern int sqlite3_step(sqlite3_stmt *);
extern int sqlite3_finalize(sqlite3_stmt *);
extern int sqlite3_reset(sqlite3_stmt *);
extern int sqlite3_bind_int(sqlite3_stmt *, int, int);
extern int sqlite3_bind_int64(sqlite3_stmt *, int, long long);
extern int sqlite3_bind_text(sqlite3_stmt *, int, const char *, int, void (*)(void *));
extern int sqlite3_bind_blob(sqlite3_stmt *, int, const void *, int, void (*)(void *));
extern const unsigned char *sqlite3_column_text(sqlite3_stmt *, int);
extern long long sqlite3_column_int64(sqlite3_stmt *, int);
extern const char *sqlite3_libversion(void);
extern const char *sqlite3_errmsg(sqlite3 *);

#define SQLITE_OK 0
#define SQLITE_ROW 100
#define SQLITE_DONE 101
#define SQLITE_TRANSIENT ((void (*)(void *)) - 1)

#define ROWS 200000
#define PAGE 30
#define REPS 5
#define TARGET_MAILBOX 1 /* the inbox — the biggest, and the one people scroll */
#define DBPATH "/tmp/offset-mailbox-probe.db"

static uint64_t rng_state = 0x9E3779B97F4A7C15ULL;
static uint32_t rnd(uint32_t bound) {
  rng_state ^= rng_state << 13;
  rng_state ^= rng_state >> 7;
  rng_state ^= rng_state << 17;
  return (uint32_t) (rng_state % bound);
}

static const char *GIVEN[] = {"Alex",  "Łukasz", "Ana",   "Émile", "Ivan",   "Zoe",
                              "Ökonom", "Ærik",  "Søren",  "Mária", "Dmitri", "Yuki",
                              "Aisha", "Nguyễn", "Björn", "Chloé", "Ştefan", "Ana-María"};
static const char *SURNAME[] = {"Rivera",    "Śmigiel",  "Kowalczyk", "Dubois",   "Petrov",
                                "Lindqvist", "Hoffmann", "O'Sullivan", "Nakamura", "Rossi",
                                "Fernández", "Novák",    "Þórsdóttir", "Kaya",     "Andersen"};
#define NGIVEN ((int) (sizeof(GIVEN) / sizeof(GIVEN[0])))
#define NSURNAME ((int) (sizeof(SURNAME) / sizeof(SURNAME[0])))

static double now_ms(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return ts.tv_sec * 1000.0 + ts.tv_nsec / 1.0e6;
}
static int cmp_double(const void *a, const void *b) {
  double x = *(const double *) a, y = *(const double *) b;
  return (x > y) - (x < y);
}
static void run(sqlite3 *db, const char *sql) {
  char *err = NULL;
  if (sqlite3_exec(db, sql, NULL, NULL, &err) != SQLITE_OK) {
    fprintf(stderr, "FAIL exec [%.80s]: %s\n", sql, err ? err : "?");
    exit(1);
  }
}
static void must(sqlite3 *db, int rc, const char *what) {
  if (rc != SQLITE_OK && rc != SQLITE_DONE && rc != SQLITE_ROW) {
    fprintf(stderr, "FAIL %s: %s\n", what, sqlite3_errmsg(db));
    exit(1);
  }
}

/* Returns 1 if the plan sorts into a temp b-tree. Prints it either way: for S1
 * a sort may BE the answer, so this reports rather than aborts. */
static int plan(sqlite3 *db, const char *label, const char *sql) {
  char buf[2048];
  snprintf(buf, sizeof buf, "EXPLAIN QUERY PLAN %s", sql);
  sqlite3_stmt *st = NULL;
  must(db, sqlite3_prepare_v2(db, buf, -1, &st, NULL), "prepare plan");
  printf("  %-3s ", label);
  int sorts = 0, first = 1;
  while (sqlite3_step(st) == SQLITE_ROW) {
    const unsigned char *d = sqlite3_column_text(st, 3);
    if (!d) continue;
    if (strstr((const char *) d, "TEMP B-TREE")) sorts = 1;
    printf("%s%s", first ? "" : "\n      ", d);
    first = 0;
  }
  sqlite3_finalize(st);
  printf("%s\n", sorts ? "   ← SORTS" : "");
  return sorts;
}

/* Runs the query and captures the ids it returns, so the three shapes can be
 * required to agree. */
static double timed(sqlite3 *db, const char *sql, int depth, int reps, long long *ids,
                    int *nids) {
  double t[16];
  for (int i = 0; i < reps; i++) {
    sqlite3_stmt *st = NULL;
    must(db, sqlite3_prepare_v2(db, sql, -1, &st, NULL), "prepare timed");
    sqlite3_bind_int(st, 1, TARGET_MAILBOX);
    sqlite3_bind_int(st, 2, depth);
    double t0 = now_ms();
    int n = 0;
    while (sqlite3_step(st) == SQLITE_ROW) {
      if (i == 0 && ids && n < PAGE) ids[n] = sqlite3_column_int64(st, 0);
      n++;
    }
    t[i] = now_ms() - t0;
    if (i == 0 && nids) *nids = n;
    sqlite3_finalize(st);
  }
  qsort(t, reps, sizeof(double), cmp_double);
  return t[reps / 2];
}

int main(void) {
  printf("SQLite %s (bundled, from target/) · ICU %s\n\n", sqlite3_libversion(), U_ICU_VERSION);
  remove(DBPATH);
  remove("/tmp/offset-mailbox-probe.db-wal");
  remove("/tmp/offset-mailbox-probe.db-shm");

  sqlite3 *db = NULL;
  must(db, sqlite3_open(DBPATH, &db), "open");
  run(db, "PRAGMA journal_mode = WAL;");
  run(db,
      "PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;"
      "PRAGMA cache_size = -64000; PRAGMA mmap_size = 268435456; PRAGMA temp_store = MEMORY;"
      "PRAGMA auto_vacuum = INCREMENTAL; PRAGMA wal_autocheckpoint = 4000;");

  run(db,
      "CREATE TABLE messages ("
      " id INTEGER PRIMARY KEY, sender_name TEXT, sender_addr TEXT,"
      " sender_display TEXT NOT NULL, sender_sort_key BLOB,"
      " subject TEXT, date_received INTEGER NOT NULL,"
      " mailbox_id INTEGER);" /* S2 only — the denormalised bound */
      "CREATE TABLE message_mailboxes ("
      " message_id INTEGER NOT NULL, mailbox_id INTEGER NOT NULL,"
      " sender_sort_key BLOB, sender_display TEXT," /* S3 only — the carried key */
      " date_received INTEGER,"                     /* D3 only — the carried date */
      " PRIMARY KEY (message_id, mailbox_id));");

  UErrorCode ec = U_ZERO_ERROR;
  UCollator *coll = ucol_open("en", &ec);
  if (U_FAILURE(ec)) {
    fprintf(stderr, "FAIL ucol_open: %s\n", u_errorName(ec));
    return 1;
  }

  printf("Building %d messages across 12 mailboxes…\n", ROWS);
  double t0 = now_ms();
  run(db, "BEGIN;");
  sqlite3_stmt *im = NULL, *ix = NULL;
  must(db,
       sqlite3_prepare_v2(db,
                          "INSERT INTO messages(id,sender_name,sender_addr,sender_display,"
                          "sender_sort_key,subject,date_received,mailbox_id)"
                          " VALUES(?,?,?,?,?,?,?,?)",
                          -1, &im, NULL),
       "prep msg");
  must(db,
       sqlite3_prepare_v2(db,
                          "INSERT INTO message_mailboxes(message_id,mailbox_id,"
                          "sender_sort_key,sender_display,date_received) VALUES(?,?,?,?,?)",
                          -1, &ix, NULL),
       "prep mm");

  long long memberships = 0, inbox_rows = 0, extra_key_bytes = 0;
  for (int i = 1; i <= ROWS; i++) {
    char name[128], addr[128], subject[128];
    snprintf(name, sizeof name, "%s %s", GIVEN[rnd(NGIVEN)], SURNAME[rnd(NSURNAME)]);
    snprintf(addr, sizeof addr, "user%u@example%u.com", rnd(90000) + 10000, rnd(400));
    snprintf(subject, sizeof subject, "Re: thread %u about the quarterly thing", rnd(50000));
    int anonymous = (rnd(100) < 15);
    const char *display = anonymous ? addr : name;

    UChar u[256];
    int32_t ulen = 0;
    u_strFromUTF8(u, 256, &ulen, display, -1, &ec);
    uint8_t key[512];
    int32_t klen = ucol_getSortKey(coll, u, ulen, key, sizeof key);
    if (klen <= 0) {
      fprintf(stderr, "FAIL sort key\n");
      return 1;
    }

    /* Skewed like a real account: the inbox holds ~40%, archive ~35%, and the
     * ten small mailboxes share the rest. A uniform split would make the inbox
     * a twelfth of the mail and flatter S1 enormously. */
    uint32_t r = rnd(100);
    int primary = (r < 40) ? 1 : (r < 75) ? 2 : (int) (3 + rnd(10));

    sqlite3_bind_int64(im, 1, i);
    if (anonymous) sqlite3_bind_text(im, 2, NULL, -1, SQLITE_TRANSIENT);
    else sqlite3_bind_text(im, 2, name, -1, SQLITE_TRANSIENT);
    sqlite3_bind_text(im, 3, addr, -1, SQLITE_TRANSIENT);
    sqlite3_bind_text(im, 4, display, -1, SQLITE_TRANSIENT);
    sqlite3_bind_blob(im, 5, key, klen, SQLITE_TRANSIENT);
    sqlite3_bind_text(im, 6, subject, -1, SQLITE_TRANSIENT);
    /* ⚠ Coarse on purpose: ~7 messages share each minute, so `date_received`
     * TIES and the `id` tiebreak is exercised. Strictly increasing timestamps
     * would make the default sort a unique key and hide whether the tiebreak is
     * indexable — the same trap as a collation fixture with nothing to reorder. */
    long long recv = 1700000000LL + (long long) (i / 7) * 60;
    sqlite3_bind_int64(im, 7, recv);
    sqlite3_bind_int(im, 8, primary);
    if (sqlite3_step(im) != SQLITE_DONE) must(db, 1, "msg step");
    sqlite3_reset(im);

    /* Membership: the primary mailbox always, plus a label on ~20% of mail —
     * which is the case S2's denormalised column cannot represent at all. */
    /* ⚠ The secondary label must be able to land on the TARGET mailbox. The
     * first version drew it from mailboxes 3-12 only, so mailbox 1 had no
     * label-only members, S2 saw 80092 of 80092 rows, and the control that
     * exists to disqualify S2 measured nothing. The probe's own depth-0 guard
     * caught it — a fixture that agrees with itself proves nothing. */
    int boxes[2] = {primary, -1};
    if (rnd(100) < 20) {
      int second = (int) (1 + rnd(12));
      if (second != primary) boxes[1] = second;
    }
    for (int b = 0; b < 2; b++) {
      if (boxes[b] < 0) continue;
      sqlite3_bind_int64(ix, 1, i);
      sqlite3_bind_int(ix, 2, boxes[b]);
      sqlite3_bind_blob(ix, 3, key, klen, SQLITE_TRANSIENT);
      sqlite3_bind_text(ix, 4, display, -1, SQLITE_TRANSIENT);
      sqlite3_bind_int64(ix, 5, recv);
      if (sqlite3_step(ix) != SQLITE_DONE) must(db, 1, "mm step");
      sqlite3_reset(ix);
      memberships++;
      extra_key_bytes += klen + (long long) strlen(display);
      if (boxes[b] == TARGET_MAILBOX) inbox_rows++;
    }
  }
  sqlite3_finalize(im);
  sqlite3_finalize(ix);
  run(db, "COMMIT;");
  printf("  %.0f ms · %lld memberships over %d messages · mailbox %d holds %lld rows (%.1f%%)\n",
         now_ms() - t0, memberships, ROWS, TARGET_MAILBOX, inbox_rows,
         100.0 * inbox_rows / ROWS);
  printf("  S3's carried key+display costs %lld extra bytes (%.1f MB) across memberships\n\n",
         extra_key_bytes, extra_key_bytes / 1048576.0);

  run(db, "CREATE INDEX idx_msg_sender_sort ON messages(sender_sort_key, sender_display, id);");
  run(db, "CREATE INDEX idx_mm_mailbox ON message_mailboxes(mailbox_id);");
  run(db, "CREATE INDEX idx_s2 ON messages(mailbox_id, sender_sort_key, sender_display, id);");
  run(db,
      "CREATE INDEX idx_s3 ON message_mailboxes"
      "(mailbox_id, sender_sort_key, sender_display, message_id);");

  const char *S1 = "SELECT m.id, m.sender_display FROM messages m"
                   " WHERE EXISTS (SELECT 1 FROM message_mailboxes mm"
                   "               WHERE mm.message_id = m.id AND mm.mailbox_id = ?1)"
                   " ORDER BY m.sender_sort_key, m.sender_display, m.id LIMIT 30 OFFSET ?2";
  const char *S2 = "SELECT id, sender_display FROM messages WHERE mailbox_id = ?1"
                   " ORDER BY sender_sort_key, sender_display, id LIMIT 30 OFFSET ?2";
  const char *S3 = "SELECT mm.message_id, mm.sender_display FROM message_mailboxes mm"
                   " WHERE mm.mailbox_id = ?1"
                   " ORDER BY mm.sender_sort_key, mm.sender_display, mm.message_id"
                   " LIMIT 30 OFFSET ?2";

  printf("Query plans\n");
  int s1_sorts = plan(db, "S1", S1);
  plan(db, "S2", S2);
  int s3_sorts = plan(db, "S3", S3);
  if (s3_sorts) {
    printf("\n  ✗ S3 sorts into a temp b-tree — its whole point is that it does not. "
           "The index is wrong; the numbers would be meaningless.\n");
    return 1;
  }
  printf("\n");

  /* Depths inside the mailbox, not globally. */
  int depths[] = {0, 1000, 10000, 40000, (int) inbox_rows - PAGE};
  const char *labels[] = {"0", "1k", "10k", "40k", "deepest"};
  int nd = 5;

  printf("Depth WITHIN mailbox %d, median of %d, ms\n", TARGET_MAILBOX, REPS);
  printf("  %-9s  %12s  %12s  %12s\n", "depth", "S1 exists", "S2 denorm", "S3 carried");
  double worst_s1 = 0, worst_s3 = 0;
  int agree = 1, s2_divergences = 0;
  for (int d = 0; d < nd; d++) {
    long long a[PAGE], b[PAGE], c[PAGE];
    int na = 0, nb = 0, nc = 0;
    double t1 = timed(db, S1, depths[d], REPS, a, &na);
    double t2 = timed(db, S2, depths[d], REPS, b, &nb);
    double t3 = timed(db, S3, depths[d], REPS, c, &nc);
    if (t1 > worst_s1) worst_s1 = t1;
    if (t3 > worst_s3) worst_s3 = t3;
    printf("  %-9s  %12.3f  %12.3f  %12.3f\n", labels[d], t1, t2, t3);

    /* THE control. S1 and S3 must return identical rows in identical order, or
     * the three columns are timings of three different questions. S2 is
     * EXCLUDED from the comparison on purpose — it cannot see label
     * memberships, so it legitimately returns a different, smaller set. That
     * divergence is itself the evidence that S2 is not a candidate. */
    if (na != nc) {
      printf("      ✗ S1 returned %d rows, S3 returned %d\n", na, nc);
      agree = 0;
    } else {
      for (int k = 0; k < na; k++)
        if (a[k] != c[k]) {
          printf("      ✗ S1 and S3 disagree at row %d: %lld vs %lld\n", k, a[k], c[k]);
          agree = 0;
          break;
        }
    }
    /* S2 is compared but NOT required to agree: it cannot see label
     * memberships, so it must return a DIFFERENT set. If it agrees everywhere,
     * the fixture contains no multi-mailbox message in this mailbox and the
     * disqualification is untested rather than passed. */
    int s2_same = (nb == na);
    if (s2_same)
      for (int k = 0; k < na; k++)
        if (a[k] != b[k]) { s2_same = 0; break; }
    if (!s2_same) s2_divergences++;
  }

  printf("\nControls\n");
  printf("  %s S1/S3 agreement: identical ids in identical order at every depth\n",
         agree ? "✓" : "✗");
  if (!agree) {
    printf("\n  The three columns time three different questions. Stopping.\n");
    return 1;
  }
  printf("  %s S1 %s\n", s1_sorts ? "!" : "·",
         s1_sorts ? "sorts into a temp b-tree — its cost is a sort, not a walk"
                  : "streams in index order; its cost is the walk over the GLOBAL ordering");

  /* C2 — drop S3's index. It must collapse. */
  double s3_with = timed(db, S3, depths[nd - 1], REPS, NULL, NULL);
  run(db, "DROP INDEX idx_s3;");
  double s3_without = timed(db, S3, depths[nd - 1], REPS, NULL, NULL);
  run(db,
      "CREATE INDEX idx_s3 ON message_mailboxes"
      "(mailbox_id, sender_sort_key, sender_display, message_id);");
  printf("  %s S3 deepest: %.3f ms with its index, %.3f ms without (%.0fx)\n",
         (s3_without > s3_with * 5) ? "✓" : "✗", s3_with, s3_without, s3_without / s3_with);

  /* S2 excluded from the agreement check because it cannot represent labels.
   * Show how many rows it loses, so "not a candidate" is a number. */
  sqlite3_stmt *st = NULL;
  sqlite3_prepare_v2(db,
                     "SELECT (SELECT COUNT(*) FROM message_mailboxes WHERE mailbox_id=?1),"
                     " (SELECT COUNT(*) FROM messages WHERE mailbox_id=?1)",
                     -1, &st, NULL);
  sqlite3_bind_int(st, 1, TARGET_MAILBOX);
  if (sqlite3_step(st) == SQLITE_ROW) {
    long long mm_rows = sqlite3_column_int64(st, 0), denorm_rows = sqlite3_column_int64(st, 1);
    printf("  %s S2's denormalised column sees %lld of mailbox %d's %lld rows — it loses "
           "%lld label memberships\n",
           (denorm_rows < mm_rows) ? "✓" : "✗", denorm_rows, TARGET_MAILBOX, mm_rows,
           mm_rows - denorm_rows);
    printf("  %s S2 returned a different page from S1 at %d of %d depths\n",
           s2_divergences > 0 ? "✓" : "✗", s2_divergences, nd);
    if (denorm_rows >= mm_rows || s2_divergences == 0) {
      printf("\n  ✗ S2's disqualification is UNTESTED: this fixture put no label-only\n"
             "    message in mailbox %d, so S2 looks complete when it is not.\n",
             TARGET_MAILBOX);
      sqlite3_finalize(st);
      return 1;
    }
  }
  sqlite3_finalize(st);

  /* ================= the DEFAULT ordering, which has the same shape =========
   *
   * Everything above orders by sender, which is a column the schema does not yet
   * have. `date_received` is the DEFAULT sort and it is already in 06 §3 — with
   * `idx_msg_date_recv` on `messages` and `idx_msg_mailbox_date` on
   * `message_mailboxes`. If the amplification above is really about filtering
   * after ordering, it cannot care which column is ordered by, and the default
   * sort is already broken in the shipped schema rather than in a proposal.
   *
   * ⚠ 06 §3's index is NAMED `idx_msg_mailbox_date` and is defined as
   * `ON message_mailboxes(mailbox_id)` — there is no date column in it. The name
   * promises an ordering the definition cannot supply. */
  printf("\n================ default ordering: date_received ================\n\n");

  /* ⚠ The sender indexes MUST go before this section. The first version left
   * them in place and SQLite picked `idx_s3` as a covering index for D0 —
   * `(mailbox_id, sender_sort_key, sender_display, message_id)` happens to cover
   * `message_id` for a mailbox, which `idx_msg_mailbox_date(mailbox_id)` does
   * not. So D0 was measured against a schema carrying a helper this probe had
   * added, while its own comment claimed it was measured against 06 §3 as
   * written. Dropped here so that claim is true. */
  run(db, "DROP INDEX idx_s2;");
  run(db, "DROP INDEX idx_s3;");
  run(db, "DROP INDEX idx_msg_sender_sort;");
  run(db, "CREATE INDEX idx_msg_date_recv ON messages(date_received DESC);");

  const char *D0 = "SELECT m.id, m.date_received FROM messages m"
                   " JOIN message_mailboxes mm ON mm.message_id = m.id"
                   " WHERE mm.mailbox_id = ?1"
                   " ORDER BY m.date_received DESC, m.id DESC LIMIT 30 OFFSET ?2";
  const char *D1 = "SELECT m.id, m.date_received FROM messages m"
                   " WHERE EXISTS (SELECT 1 FROM message_mailboxes mm"
                   "               WHERE mm.message_id = m.id AND mm.mailbox_id = ?1)"
                   " ORDER BY m.date_received DESC, m.id DESC LIMIT 30 OFFSET ?2";
  const char *D3 = "SELECT mm.message_id, mm.date_received FROM message_mailboxes mm"
                   " WHERE mm.mailbox_id = ?1"
                   " ORDER BY mm.date_received DESC, mm.message_id DESC LIMIT 30 OFFSET ?2";

  printf("Plans with 06 §3's indexes as written (no date in message_mailboxes)\n");
  int d0_sorts = plan(db, "D0", D0);
  int d1_sorts = plan(db, "D1", D1);
  printf("\n");

  /* D3's index is created only now, so D0 and D1 above were planned against the
   * schema as 06 §3 actually writes it. */
  run(db, "CREATE INDEX idx_d3 ON message_mailboxes(mailbox_id, date_received, message_id);");
  printf("Plan with the date carried into message_mailboxes\n");
  int d3_sorts = plan(db, "D3", D3);
  printf("\n");

  printf("Depth WITHIN mailbox %d, median of %d, ms\n", TARGET_MAILBOX, REPS);
  printf("  %-9s  %12s  %12s  %12s\n", "depth", "D0 join", "D1 exists", "D3 carried");

  int d_agree = 1;
  double worst_d = 0, best_d3 = 0;
  for (int d = 0; d < nd; d++) {
    long long a[PAGE], b[PAGE], c[PAGE];
    int na = 0, nb = 0, nc = 0;
    double t0d = timed(db, D0, depths[d], REPS, a, &na);
    double t1d = timed(db, D1, depths[d], REPS, b, &nb);
    double t3d = timed(db, D3, depths[d], REPS, c, &nc);
    if (t0d > worst_d) worst_d = t0d;
    best_d3 = t3d;
    printf("  %-9s  %12.3f  %12.3f  %12.3f\n", labels[d], t0d, t1d, t3d);
    if (na != nb || na != nc) {
      printf("      ✗ row counts differ: D0 %d, D1 %d, D3 %d\n", na, nb, nc);
      d_agree = 0;
    } else {
      for (int k = 0; k < na; k++)
        if (a[k] != b[k] || a[k] != c[k]) {
          printf("      ✗ disagree at row %d: D0 %lld, D1 %lld, D3 %lld\n", k, a[k], b[k], c[k]);
          d_agree = 0;
          break;
        }
    }
  }

  printf("\nControls\n");
  printf("  %s D0/D1/D3 agreement: identical ids in identical order at every depth\n",
         d_agree ? "✓" : "✗");
  printf("  %s D0 %s · %s D1 %s · %s D3 %s\n", d0_sorts ? "!" : "·",
         d0_sorts ? "SORTS" : "streams", d1_sorts ? "!" : "·", d1_sorts ? "SORTS" : "streams",
         d3_sorts ? "!" : "·", d3_sorts ? "SORTS" : "streams");
  if (!d_agree) {
    printf("\n  The columns time different questions. Stopping.\n");
    return 1;
  }
  /* Ties must actually be present, or the id tiebreak was never exercised. */
  sqlite3_stmt *tc = NULL;
  sqlite3_prepare_v2(db,
                     "SELECT COUNT(*) FROM (SELECT date_received FROM message_mailboxes"
                     " WHERE mailbox_id=?1 GROUP BY date_received HAVING COUNT(*) > 1)",
                     -1, &tc, NULL);
  sqlite3_bind_int(tc, 1, TARGET_MAILBOX);
  if (sqlite3_step(tc) == SQLITE_ROW) {
    long long tied = sqlite3_column_int64(tc, 0);
    printf("  %s %lld timestamps in mailbox %d are shared by more than one message, so the "
           "id tiebreak is exercised\n",
           tied > 0 ? "✓" : "✗", tied, TARGET_MAILBOX);
    if (tied == 0) {
      printf("\n  ✗ No ties: the default ordering was a unique key here, so nothing "
             "tested the tiebreak.\n");
      sqlite3_finalize(tc);
      return 1;
    }
  }
  sqlite3_finalize(tc);

  printf("\nWorst page in mailbox %d: sender S1 %.3f ms, sender S3 %.3f ms; "
         "date D0 %.3f ms, date D3 %.3f ms.\n",
         TARGET_MAILBOX, worst_s1, worst_s3, worst_d, best_d3);
  ucol_close(coll);
  sqlite3_close(db);
  return 0;
}
