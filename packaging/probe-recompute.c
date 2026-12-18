/* The locale recompute as a SCHEDULING problem, not a duration.
 *
 * mm-churn-2026-08-13.md measured the full recompute at ~1 s on 200k messages
 * and stopped there, because a number is not a design. `lm-store` is
 * single-writer with a reader pool, so a one-second write is one second of
 * queued writes — and the obvious mitigation, chunking it, is the one this
 * probe exists to test, because it trades a stall for something worse.
 *
 * ⚠ THE POINT. Chunking a recompute means committing a table in which SOME rows
 * carry keys from the old locale and some from the new. Those keys are not
 * comparable. A reader ordering by `sender_sort_key` mid-flight does not get the
 * old order, and does not get the new order — it gets an order that is neither,
 * and it is not obviously wrong to look at. That is a correctness question
 * disguised as a performance one, so this probe reads from a SECOND CONNECTION
 * mid-recompute and compares against both endpoints.
 *
 * Three schedules, each on a fresh database:
 *
 *   M1  one transaction: compute and update inside a single write txn.
 *   M2  chunked: commit every CHUNK rows.
 *   M3  staged: compute into a side table OUTSIDE the write transaction, then
 *       apply in one. The ICU work is the slow part and it does not need the
 *       writer held; this measures how short the exclusive window can get.
 *
 * The locale really changes — `en` to `sv`, a pair probe-sortkey.c proved
 * discriminates (Swedish moves Æ and Ö to the end). A recompute between two
 * locales that order identically would show nothing, in the way a collation
 * fixture with nothing to reorder shows nothing.
 *
 *   docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 bash -c '
 *     L=/work/dist/Lm-mail.AppDir/usr/lib
 *     A=$(find /work/target -name libsqlite3.a -path "*release*" | head -1)
 *     gcc -O2 -o /tmp/rec packaging/probe-recompute.c "$A" \
 *         -L"$L" -licui18n -licuuc -licudata -Wl,-rpath,"$L" -lpthread -ldl -lm
 *     /tmp/rec' */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <stdint.h>
#include <sys/stat.h>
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
#define CHUNK 10000
#define TOPN 30
#define DBPATH "/tmp/recompute-probe.db"
#define WALPATH "/tmp/recompute-probe.db-wal"

static uint64_t rs = 0x9E3779B97F4A7C15ULL;
static uint32_t rnd(uint32_t b) {
  rs ^= rs << 13;
  rs ^= rs >> 7;
  rs ^= rs << 17;
  return (uint32_t) (rs % b);
}
/* Æ and Ö are in here because they are exactly what `sv` reorders. */
static const char *GIVEN[] = {"Alex",  "Łukasz", "Ana",   "Émile", "Ivan",   "Zoe",
                              "Ökonom", "Ærik",  "Søren",  "Mária", "Dmitri", "Yuki",
                              "Aisha", "Nguyễn", "Björn", "Chloé", "Ştefan", "Ærika"};
static const char *SURNAME[] = {"Rivera",   "Śmigiel",   "Ödegaard", "Dubois",   "Petrov",
                                "Ærtebjerg", "Hoffmann", "Ångström", "Nakamura", "Rossi",
                                "Fernández", "Novák",    "Þórsdóttir", "Kaya",   "Andersen"};
#define NG ((int) (sizeof(GIVEN) / sizeof(GIVEN[0])))
#define NS ((int) (sizeof(SURNAME) / sizeof(SURNAME[0])))

static double now_ms(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return ts.tv_sec * 1000.0 + ts.tv_nsec / 1.0e6;
}
static void run(sqlite3 *db, const char *sql) {
  char *e = NULL;
  if (sqlite3_exec(db, sql, NULL, NULL, &e) != SQLITE_OK) {
    fprintf(stderr, "FAIL [%.70s]: %s\n", sql, e ? e : "?");
    exit(1);
  }
}
static long long wal_bytes(void) {
  struct stat st;
  return stat(WALPATH, &st) == 0 ? (long long) st.st_size : 0;
}
static void key_of(UCollator *c, const char *s, uint8_t *k, int32_t *kl) {
  UErrorCode ec = U_ZERO_ERROR;
  UChar u[256];
  int32_t ul = 0;
  u_strFromUTF8(u, 256, &ul, s, -1, &ec);
  *kl = ucol_getSortKey(c, u, ul, k, 512);
  if (*kl <= 0) {
    fprintf(stderr, "FAIL key\n");
    exit(1);
  }
}

/* Top N message ids by sort key, read on the connection given — used from the
 * READER connection while the writer is mid-recompute. */
static void top_ids_col(sqlite3 *db, const char *col, long long *out, int *n) {
  char sql[256];
  snprintf(sql, sizeof sql, "SELECT id FROM messages ORDER BY %s, sender_display, id LIMIT 30",
           col);
  sqlite3_stmt *st = NULL;
  if (sqlite3_prepare_v2(db, sql, -1, &st, NULL) != SQLITE_OK) {
    fprintf(stderr, "FAIL prepare top: %s\n", sqlite3_errmsg(db));
    exit(1);
  }
  *n = 0;
  while (sqlite3_step(st) == SQLITE_ROW) out[(*n)++] = sqlite3_column_int64(st, 0);
  sqlite3_finalize(st);
}
static void top_ids(sqlite3 *db, long long *out, int *n) {
  top_ids_col(db, "sender_sort_key", out, n);
}
static int same(const long long *a, const long long *b, int n) {
  for (int i = 0; i < n; i++)
    if (a[i] != b[i]) return 0;
  return 1;
}

static sqlite3 *fresh(UCollator *en) {
  remove(DBPATH);
  remove(WALPATH);
  remove("/tmp/recompute-probe.db-shm");
  sqlite3 *db = NULL;
  sqlite3_open(DBPATH, &db);
  run(db, "PRAGMA journal_mode = WAL;");
  run(db,
      "PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000; PRAGMA cache_size = -64000;"
      "PRAGMA mmap_size = 268435456; PRAGMA temp_store = MEMORY;"
      "PRAGMA auto_vacuum = INCREMENTAL; PRAGMA wal_autocheckpoint = 4000;");
  run(db,
      "CREATE TABLE messages(id INTEGER PRIMARY KEY, sender_display TEXT NOT NULL,"
      " sender_sort_key BLOB);");
  rs = 0x9E3779B97F4A7C15ULL;
  run(db, "BEGIN;");
  sqlite3_stmt *ins = NULL;
  sqlite3_prepare_v2(db, "INSERT INTO messages VALUES(?,?,?)", -1, &ins, NULL);
  for (int i = 1; i <= ROWS; i++) {
    char d[128];
    snprintf(d, sizeof d, "%s %s", GIVEN[rnd(NG)], SURNAME[rnd(NS)]);
    uint8_t k[512];
    int32_t kl;
    key_of(en, d, k, &kl);
    sqlite3_bind_int64(ins, 1, i);
    sqlite3_bind_text(ins, 2, d, -1, SQLITE_TRANSIENT);
    sqlite3_bind_blob(ins, 3, k, kl, SQLITE_TRANSIENT);
    sqlite3_step(ins);
    sqlite3_reset(ins);
  }
  sqlite3_finalize(ins);
  run(db, "COMMIT;");
  run(db, "CREATE INDEX idx_msg_sender_sort ON messages(sender_sort_key, sender_display, id);");
  run(db, "PRAGMA wal_checkpoint(TRUNCATE);");
  return db;
}

/* Every row's display string and its NEW key, computed once. */
typedef struct {
  long long id;
  uint8_t key[64];
  int32_t klen;
} NewKey;

static NewKey *compute_all(sqlite3 *db, UCollator *sv, double *ms) {
  NewKey *nk = malloc(sizeof(NewKey) * ROWS);
  sqlite3_stmt *st = NULL;
  sqlite3_prepare_v2(db, "SELECT id, sender_display FROM messages ORDER BY id", -1, &st, NULL);
  double t = now_ms();
  int n = 0;
  while (sqlite3_step(st) == SQLITE_ROW && n < ROWS) {
    uint8_t k[512];
    int32_t kl;
    key_of(sv, (const char *) sqlite3_column_text(st, 1), k, &kl);
    /* ⚠ Fail rather than truncate. A silently shortened sort key still compares,
     * still looks like a key, and orders wrongly — the same class of bug as a
     * silently truncated exec path. */
    if (kl > (int32_t) sizeof nk[n].key) {
      fprintf(stderr, "FAIL: sort key %d B exceeds the %zu B slot\n", kl, sizeof nk[n].key);
      exit(1);
    }
    nk[n].id = sqlite3_column_int64(st, 0);
    memcpy(nk[n].key, k, kl);
    nk[n].klen = kl;
    n++;
  }
  sqlite3_finalize(st);
  *ms = now_ms() - t;
  return nk;
}

int main(void) {
  printf("SQLite %s (bundled, from target/) · ICU %s\n", sqlite3_libversion(), U_ICU_VERSION);
  printf("%d messages, recompute en -> sv, chunk %d\n\n", ROWS, CHUNK);

  UErrorCode ec = U_ZERO_ERROR;
  UCollator *en = ucol_open("en", &ec);
  UCollator *sv = ucol_open("sv", &ec);
  if (U_FAILURE(ec)) {
    fprintf(stderr, "FAIL ucol_open\n");
    return 1;
  }

  long long before[TOPN], after[TOPN], mid[TOPN];
  int nb = 0, na = 0, nm = 0;

  /* ---- endpoints, so "neither" is a checkable claim ---------------------- */
  sqlite3 *db = fresh(en);
  top_ids(db, before, &nb);
  NewKey *nk = compute_all(db, sv, &(double) {0});
  run(db, "BEGIN;");
  sqlite3_stmt *up = NULL;
  sqlite3_prepare_v2(db, "UPDATE messages SET sender_sort_key = ?2 WHERE id = ?1", -1, &up, NULL);
  for (int i = 0; i < ROWS; i++) {
    sqlite3_bind_int64(up, 1, nk[i].id);
    sqlite3_bind_blob(up, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
    sqlite3_step(up);
    sqlite3_reset(up);
  }
  sqlite3_finalize(up);
  run(db, "COMMIT;");
  top_ids(db, after, &na);
  free(nk);
  sqlite3_close(db);

  if (nb != TOPN || na != TOPN || same(before, after, TOPN)) {
    printf("✗ The two locales produce the same top-30, so this fixture cannot\n"
           "  observe a recompute at all. Nothing below would mean anything.\n");
    return 1;
  }
  printf("✓ endpoints differ: en and sv give different top-30, so a partial\n"
         "  recompute is observable\n\n");

  printf("  %-26s %9s %11s %12s  %s\n", "schedule", "total", "exclusive", "peak WAL",
         "reader mid-flight sees");

  /* ---- M1: one transaction --------------------------------------------- */
  {
    db = fresh(en);
    sqlite3 *rd = NULL;
    sqlite3_open(DBPATH, &rd);
    run(rd, "PRAGMA busy_timeout = 5000;");
    double cms = 0;
    nk = compute_all(db, sv, &cms);
    double t = now_ms();
    run(db, "BEGIN IMMEDIATE;");
    double x = now_ms();
    sqlite3_prepare_v2(db, "UPDATE messages SET sender_sort_key = ?2 WHERE id = ?1", -1, &up,
                       NULL);
    long long peak = 0;
    for (int i = 0; i < ROWS; i++) {
      sqlite3_bind_int64(up, 1, nk[i].id);
      sqlite3_bind_blob(up, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
      sqlite3_step(up);
      sqlite3_reset(up);
      if (i == ROWS / 2) top_ids(rd, mid, &nm); /* read while the txn is open */
      if ((i & 8191) == 0 && wal_bytes() > peak) peak = wal_bytes();
    }
    sqlite3_finalize(up);
    double excl = now_ms() - x;
    run(db, "COMMIT;");
    if (wal_bytes() > peak) peak = wal_bytes();
    printf("  %-26s %8.0fms %10.0fms %11.1fMB  %s\n", "M1 one transaction", now_ms() - t + cms,
           excl, peak / 1048576.0,
           same(mid, before, TOPN) ? "the OLD order, intact"
                                   : (same(mid, after, TOPN) ? "the new order" : "NEITHER"));
    free(nk);
    sqlite3_close(rd);
    sqlite3_close(db);
  }

  /* ---- M2: chunked ------------------------------------------------------ */
  {
    db = fresh(en);
    sqlite3 *rd = NULL;
    sqlite3_open(DBPATH, &rd);
    run(rd, "PRAGMA busy_timeout = 5000;");
    double cms = 0;
    nk = compute_all(db, sv, &cms);
    double t = now_ms();
    double excl_max = 0;
    long long peak = 0;
    sqlite3_prepare_v2(db, "UPDATE messages SET sender_sort_key = ?2 WHERE id = ?1", -1, &up,
                       NULL);
    for (int i = 0; i < ROWS; i++) {
      if (i % CHUNK == 0) run(db, "BEGIN IMMEDIATE;");
      sqlite3_bind_int64(up, 1, nk[i].id);
      sqlite3_bind_blob(up, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
      sqlite3_step(up);
      sqlite3_reset(up);
      if (i % CHUNK == CHUNK - 1) {
        double x = now_ms();
        run(db, "COMMIT;");
        if (now_ms() - x > excl_max) excl_max = now_ms() - x;
        if (wal_bytes() > peak) peak = wal_bytes();
        if (i == ROWS / 2 - 1) top_ids(rd, mid, &nm); /* between commits */
      }
    }
    sqlite3_finalize(up);
    printf("  %-26s %8.0fms %10.0fms %11.1fMB  %s\n", "M2 chunked (10k)", now_ms() - t + cms,
           excl_max, peak / 1048576.0,
           same(mid, before, TOPN) ? "the OLD order, intact"
                                   : (same(mid, after, TOPN) ? "the new order" : "NEITHER"));
    free(nk);
    sqlite3_close(rd);
    sqlite3_close(db);
  }

  /* ---- M3: staged outside, applied in one ------------------------------- */
  {
    db = fresh(en);
    sqlite3 *rd = NULL;
    sqlite3_open(DBPATH, &rd);
    run(rd, "PRAGMA busy_timeout = 5000;");
    double cms = 0;
    nk = compute_all(db, sv, &cms);
    double t = now_ms();

    /* Staging is a write too, but it touches no index the reader uses. */
    run(db, "CREATE TABLE sortkey_new(message_id INTEGER PRIMARY KEY, k BLOB);");
    run(db, "BEGIN IMMEDIATE;");
    sqlite3_stmt *si = NULL;
    sqlite3_prepare_v2(db, "INSERT INTO sortkey_new VALUES(?1,?2)", -1, &si, NULL);
    for (int i = 0; i < ROWS; i++) {
      sqlite3_bind_int64(si, 1, nk[i].id);
      sqlite3_bind_blob(si, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
      sqlite3_step(si);
      sqlite3_reset(si);
    }
    sqlite3_finalize(si);
    run(db, "COMMIT;");

    long long peak = wal_bytes();
    double x = now_ms();
    run(db, "BEGIN IMMEDIATE;");
    run(db, "UPDATE messages SET sender_sort_key ="
            " (SELECT k FROM sortkey_new WHERE message_id = id);");
    top_ids(rd, mid, &nm); /* read while the apply txn is open */
    run(db, "COMMIT;");
    double excl = now_ms() - x;
    if (wal_bytes() > peak) peak = wal_bytes();
    printf("  %-26s %8.0fms %10.0fms %11.1fMB  %s\n", "M3 staged, applied once",
           now_ms() - t + cms, excl, peak / 1048576.0,
           same(mid, before, TOPN) ? "the OLD order, intact"
                                   : (same(mid, after, TOPN) ? "the new order" : "NEITHER"));
    free(nk);
    sqlite3_close(rd);
    sqlite3_close(db);
  }

  /* ---- M4: shadow TABLE, chunked populate, swap ------------------------- *
   *
   * The insight M2 and M3 between them point at: chunking is only incoherent
   * when the thing being chunked is the thing being READ. A shadow target is
   * read by nobody, so it can be filled in 10k-row commits with the live table
   * untouched, and the exclusive window collapses to one chunk plus the swap.
   * The index is created EMPTY and maintained per chunk, so no single
   * unchunkable index build appears at the end. */
  {
    db = fresh(en);
    sqlite3 *rd = NULL;
    sqlite3_open(DBPATH, &rd);
    run(rd, "PRAGMA busy_timeout = 5000;");
    double cms = 0;
    nk = compute_all(db, sv, &cms);
    double t = now_ms(), excl_max = 0;
    long long peak = 0;
    run(db, "CREATE TABLE messages_new(id INTEGER PRIMARY KEY, sender_display TEXT NOT NULL,"
            " sender_sort_key BLOB);");
    run(db, "CREATE INDEX idx_new_sort ON messages_new(sender_sort_key, sender_display, id);");
    sqlite3_prepare_v2(db,
                       "INSERT INTO messages_new VALUES(?1,"
                       " (SELECT sender_display FROM messages WHERE id = ?1), ?2)",
                       -1, &up, NULL);
    for (int i = 0; i < ROWS; i++) {
      if (i % CHUNK == 0) run(db, "BEGIN IMMEDIATE;");
      sqlite3_bind_int64(up, 1, nk[i].id);
      sqlite3_bind_blob(up, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
      sqlite3_step(up);
      sqlite3_reset(up);
      if (i % CHUNK == CHUNK - 1) {
        double x = now_ms();
        run(db, "COMMIT;");
        if (now_ms() - x > excl_max) excl_max = now_ms() - x;
        if (wal_bytes() > peak) peak = wal_bytes();
        if (i == ROWS / 2 - 1) top_ids(rd, mid, &nm);
      }
    }
    sqlite3_finalize(up);
    double x = now_ms();
    run(db, "BEGIN IMMEDIATE;");
    run(db, "DROP TABLE messages;");
    run(db, "ALTER TABLE messages_new RENAME TO messages;");
    run(db, "COMMIT;");
    double swap = now_ms() - x;
    if (swap > excl_max) excl_max = swap;
    if (wal_bytes() > peak) peak = wal_bytes();
    printf("  %-26s %8.0fms %10.0fms %11.1fMB  %s\n", "M4 shadow table + swap",
           now_ms() - t + cms, excl_max, peak / 1048576.0,
           same(mid, before, TOPN) ? "the OLD order, intact"
                                   : (same(mid, after, TOPN) ? "the new order" : "NEITHER"));
    printf("  %-26s %8s %10.0fms %11s  (the swap alone)\n", "", "", swap, "");
    long long fin[TOPN];
    int nf = 0;
    top_ids(db, fin, &nf);
    int ok = same(fin, after, TOPN);
    printf("  %-26s %8s %10s %11s  after swap: %s\n", "", "", "", "",
           ok ? "the NEW order ✓" : "✗ NOT the new order");
    /* A publish that does not publish is the whole failure mode of this shape,
     * so it exits rather than printing a cross nobody reads. */
    if (!ok) return 1;
    free(nk);
    sqlite3_close(rd);
    sqlite3_close(db);
  }

  /* ---- M5: second column + second index, flipped by one row ------------- *
   *
   * M4's swap needs DROP TABLE + RENAME on `messages`, which in the real schema
   * is the target of ON DELETE CASCADE foreign keys from five other tables. This
   * avoids that entirely: write the new keys into a SECOND column with its own
   * index — again read by nobody — and flip which one is live with a one-row
   * update to `collation_state`. The query layer reads the stamp and orders by
   * the live column. */
  {
    db = fresh(en);
    sqlite3 *rd = NULL;
    sqlite3_open(DBPATH, &rd);
    run(rd, "PRAGMA busy_timeout = 5000;");
    double cms = 0;
    nk = compute_all(db, sv, &cms);
    double t = now_ms(), excl_max = 0;
    long long peak = 0;
    run(db, "CREATE TABLE collation_state(id INTEGER PRIMARY KEY CHECK(id=1),"
            " active TEXT NOT NULL);");
    run(db, "INSERT INTO collation_state VALUES(1,'sender_sort_key');");
    run(db, "ALTER TABLE messages ADD COLUMN sender_sort_key_b BLOB;");
    run(db, "CREATE INDEX idx_sort_b ON messages(sender_sort_key_b, sender_display, id);");
    sqlite3_prepare_v2(db, "UPDATE messages SET sender_sort_key_b = ?2 WHERE id = ?1", -1, &up,
                       NULL);
    for (int i = 0; i < ROWS; i++) {
      if (i % CHUNK == 0) run(db, "BEGIN IMMEDIATE;");
      sqlite3_bind_int64(up, 1, nk[i].id);
      sqlite3_bind_blob(up, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
      sqlite3_step(up);
      sqlite3_reset(up);
      if (i % CHUNK == CHUNK - 1) {
        double x = now_ms();
        run(db, "COMMIT;");
        if (now_ms() - x > excl_max) excl_max = now_ms() - x;
        if (wal_bytes() > peak) peak = wal_bytes();
        /* The reader orders by the column collation_state still calls live. */
        if (i == ROWS / 2 - 1) top_ids_col(rd, "sender_sort_key", mid, &nm);
      }
    }
    sqlite3_finalize(up);
    double x = now_ms();
    run(db, "BEGIN IMMEDIATE;");
    run(db, "UPDATE collation_state SET active = 'sender_sort_key_b';");
    run(db, "COMMIT;");
    double flip = now_ms() - x;
    if (flip > excl_max) excl_max = flip;
    if (wal_bytes() > peak) peak = wal_bytes();
    printf("  %-26s %8.0fms %10.0fms %11.1fMB  %s\n", "M5 second column + flip",
           now_ms() - t + cms, excl_max, peak / 1048576.0,
           same(mid, before, TOPN) ? "the OLD order, intact"
                                   : (same(mid, after, TOPN) ? "the new order" : "NEITHER"));
    printf("  %-26s %8s %10.3fms %11s  (the flip alone)\n", "", "", flip, "");
    long long fin[TOPN];
    int nf = 0;
    top_ids_col(db, "sender_sort_key_b", fin, &nf);
    int ok = same(fin, after, TOPN);
    printf("  %-26s %8s %10s %11s  after flip: %s\n", "", "", "", "",
           ok ? "the NEW order ✓" : "✗ NOT the new order");
    if (!ok) return 1;
    free(nk);
    sqlite3_close(rd);
    sqlite3_close(db);
  }

  /* ---- what M4 costs in the REAL schema, which this fixture does not have -
   *
   * The tables above carry no foreign keys. 06 §3's `messages` is the target of
   * `ON DELETE CASCADE` references from message_mailboxes, message_remote_ids,
   * message_parts, fts_map and others. With `foreign_keys = ON` — which
   * `lm-store` sets and verifies — `DROP TABLE` performs an implicit delete of
   * every row first, and that fires those cascades. Demonstrated rather than
   * cited, because "the documentation says" is how two findings on this project
   * went wrong. */
  {
    remove("/tmp/fkdrop.db");
    sqlite3 *f = NULL;
    sqlite3_open("/tmp/fkdrop.db", &f);
    run(f, "PRAGMA foreign_keys = ON;");
    run(f, "CREATE TABLE messages(id INTEGER PRIMARY KEY);"
           "CREATE TABLE message_mailboxes(message_id INTEGER NOT NULL"
           "  REFERENCES messages(id) ON DELETE CASCADE, mailbox_id INTEGER NOT NULL);"
           "INSERT INTO messages VALUES(1),(2),(3);"
           "INSERT INTO message_mailboxes VALUES(1,1),(2,1),(3,2);");
    long long before_rows = 0, after_rows = 0;
    sqlite3_stmt *st = NULL;
    sqlite3_prepare_v2(f, "SELECT COUNT(*) FROM message_mailboxes", -1, &st, NULL);
    if (sqlite3_step(st) == SQLITE_ROW) before_rows = sqlite3_column_int64(st, 0);
    sqlite3_finalize(st);
    run(f, "CREATE TABLE messages_new(id INTEGER PRIMARY KEY);"
           "INSERT INTO messages_new SELECT id FROM messages;");
    run(f, "DROP TABLE messages;");
    sqlite3_prepare_v2(f, "SELECT COUNT(*) FROM message_mailboxes", -1, &st, NULL);
    if (sqlite3_step(st) == SQLITE_ROW) after_rows = sqlite3_column_int64(st, 0);
    sqlite3_finalize(st);
    sqlite3_close(f);
    printf("\nM4 against a schema WITH foreign keys (this fixture has none)\n");
    printf("  %s DROP TABLE messages with foreign_keys=ON took message_mailboxes from "
           "%lld rows to %lld\n",
           after_rows < before_rows ? "✗" : "·", before_rows, after_rows);
    if (after_rows < before_rows)
      printf("    The implicit delete fires ON DELETE CASCADE. In 06 §3 that is every\n"
             "    membership, remote id, part and FTS mapping in the database. M4 is not\n"
             "    available for `messages` without disabling FK enforcement mid-swap.\n");
  }

  printf("\n  \"exclusive\" is the window in which the single writer is held and every\n"
         "  other write queues behind it. Under WAL, readers are never blocked —\n"
         "  what varies is WHICH ordering they see.\n");
  ucol_close(en);
  ucol_close(sv);
  return 0;
}
