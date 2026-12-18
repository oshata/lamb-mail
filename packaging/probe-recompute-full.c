/* The recompute over BOTH tables — replacing an estimate quoted three times.
 *
 * recompute-schedule-2026-08-13.md measured `messages` only and said so, then
 * called 419 ms an under-estimate and reasoned that the real figure was "~0.8-1 s
 * once message_mailboxes is counted". That reasoning appeared in a spike, in
 * HANDOFF and in a commit message, and it decided which schedule 06 §3 specifies.
 * It was never measured. This measures it.
 *
 * ⚠ Why it might NOT be a simple doubling, which is the whole reason to check:
 * `message_mailboxes` has ~1.19 rows per message, its key index is WIDER (it
 * leads with `mailbox_id`), and its primary key is `(message_id, mailbox_id)`
 * rather than a rowid — so the update path and the index maintenance are not the
 * same work at 1.19x the volume.
 *
 * Two schedules only, because the other three are settled:
 *
 *   F1  one transaction over both tables — what 06 §3 said this morning.
 *   F5  the shadow column: fill the inactive slot in chunks in both tables, then
 *       publish with a one-row update — what 06 §3 says now.
 *
 * Same construction as probe-recompute.c: bundled SQLite from the build tree,
 * bundled ICU, a real locale change (en -> sv), and a SECOND CONNECTION reading
 * mid-flight, because the coherence claim is the reason the shadow column won.
 *
 *   docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 bash -c '
 *     L=/work/dist/Lm-mail.AppDir/usr/lib
 *     A=$(find /work/target -name libsqlite3.a -path "*release*" | head -1)
 *     gcc -O2 -std=gnu99 -o /tmp/recf packaging/probe-recompute-full.c "$A" \
 *         -L"$L" -licui18n -licuuc -licudata -Wl,-rpath,"$L" -lpthread -ldl -lm
 *     /tmp/recf' */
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
#define TARGET_MAILBOX 1
#define DBPATH "/tmp/recompute-full.db"
#define WALPATH "/tmp/recompute-full.db-wal"

static uint64_t rs = 0x9E3779B97F4A7C15ULL;
static uint32_t rnd(uint32_t b) {
  rs ^= rs << 13;
  rs ^= rs >> 7;
  rs ^= rs << 17;
  return (uint32_t) (rs % b);
}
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
static long long scalar(sqlite3 *db, const char *sql) {
  sqlite3_stmt *st = NULL;
  sqlite3_prepare_v2(db, sql, -1, &st, NULL);
  long long v = -1;
  if (sqlite3_step(st) == SQLITE_ROW) v = sqlite3_column_int64(st, 0);
  sqlite3_finalize(st);
  return v;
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

/* Reads the MAILBOX ordering — the query this whole line of work exists for —
 * from message_mailboxes, ordering by the slot named. */
static void top_mailbox(sqlite3 *db, const char *slot, long long *out, int *n) {
  char sql[320];
  snprintf(sql, sizeof sql,
           "SELECT message_id FROM message_mailboxes WHERE mailbox_id = %d"
           " ORDER BY %s, sender_display, message_id LIMIT %d",
           TARGET_MAILBOX, slot, TOPN);
  sqlite3_stmt *st = NULL;
  if (sqlite3_prepare_v2(db, sql, -1, &st, NULL) != SQLITE_OK) {
    fprintf(stderr, "FAIL prepare top: %s\n", sqlite3_errmsg(db));
    exit(1);
  }
  *n = 0;
  while (sqlite3_step(st) == SQLITE_ROW) out[(*n)++] = sqlite3_column_int64(st, 0);
  sqlite3_finalize(st);
}
static int same(const long long *a, const long long *b, int n) {
  for (int i = 0; i < n; i++)
    if (a[i] != b[i]) return 0;
  return 1;
}

typedef struct {
  long long id;
  uint8_t key[64];
  int32_t klen;
} NewKey;

static long long memberships;

static sqlite3 *fresh(UCollator *en) {
  remove(DBPATH);
  remove(WALPATH);
  remove("/tmp/recompute-full.db-shm");
  sqlite3 *db = NULL;
  sqlite3_open(DBPATH, &db);
  run(db, "PRAGMA journal_mode = WAL;");
  run(db,
      "PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;"
      "PRAGMA cache_size = -64000; PRAGMA mmap_size = 268435456; PRAGMA temp_store = MEMORY;"
      "PRAGMA auto_vacuum = INCREMENTAL; PRAGMA wal_autocheckpoint = 4000;");
  run(db,
      "CREATE TABLE messages(id INTEGER PRIMARY KEY, sender_display TEXT NOT NULL,"
      " sender_sort_key_a BLOB, sender_sort_key_b BLOB);"
      "CREATE TABLE message_mailboxes(message_id INTEGER NOT NULL"
      "   REFERENCES messages(id) ON DELETE CASCADE,"
      " mailbox_id INTEGER NOT NULL, sender_display TEXT,"
      " sender_sort_key_a BLOB, sender_sort_key_b BLOB,"
      " PRIMARY KEY(message_id, mailbox_id));");
  rs = 0x9E3779B97F4A7C15ULL;
  memberships = 0;
  run(db, "BEGIN;");
  sqlite3_stmt *im = NULL, *ix = NULL;
  sqlite3_prepare_v2(db, "INSERT INTO messages(id,sender_display,sender_sort_key_a)"
                         " VALUES(?,?,?)",
                     -1, &im, NULL);
  sqlite3_prepare_v2(db,
                     "INSERT INTO message_mailboxes(message_id,mailbox_id,sender_display,"
                     "sender_sort_key_a) VALUES(?,?,?,?)",
                     -1, &ix, NULL);
  for (int i = 1; i <= ROWS; i++) {
    char d[128];
    snprintf(d, sizeof d, "%s %s", GIVEN[rnd(NG)], SURNAME[rnd(NS)]);
    uint8_t k[512];
    int32_t kl;
    key_of(en, d, k, &kl);
    sqlite3_bind_int64(im, 1, i);
    sqlite3_bind_text(im, 2, d, -1, SQLITE_TRANSIENT);
    sqlite3_bind_blob(im, 3, k, kl, SQLITE_TRANSIENT);
    sqlite3_step(im);
    sqlite3_reset(im);

    uint32_t r = rnd(100);
    int primary = (r < 40) ? 1 : (r < 75) ? 2 : (int) (3 + rnd(10));
    int boxes[2] = {primary, -1};
    if (rnd(100) < 20) {
      int second = (int) (1 + rnd(12));
      if (second != primary) boxes[1] = second;
    }
    for (int b = 0; b < 2; b++) {
      if (boxes[b] < 0) continue;
      sqlite3_bind_int64(ix, 1, i);
      sqlite3_bind_int(ix, 2, boxes[b]);
      sqlite3_bind_text(ix, 3, d, -1, SQLITE_TRANSIENT);
      sqlite3_bind_blob(ix, 4, k, kl, SQLITE_TRANSIENT);
      sqlite3_step(ix);
      sqlite3_reset(ix);
      memberships++;
    }
  }
  sqlite3_finalize(im);
  sqlite3_finalize(ix);
  run(db, "COMMIT;");
  run(db, "CREATE INDEX idx_msg_sender_a ON messages(sender_sort_key_a, sender_display, id);");
  run(db, "CREATE INDEX idx_msg_sender_b ON messages(sender_sort_key_b, sender_display, id);");
  run(db, "CREATE INDEX idx_mm_sender_a ON message_mailboxes"
          "(mailbox_id, sender_sort_key_a, sender_display, message_id);");
  run(db, "CREATE INDEX idx_mm_sender_b ON message_mailboxes"
          "(mailbox_id, sender_sort_key_b, sender_display, message_id);");
  run(db, "PRAGMA wal_checkpoint(TRUNCATE);");
  return db;
}

static NewKey *compute_all(sqlite3 *db, UCollator *sv) {
  NewKey *nk = malloc(sizeof(NewKey) * ROWS);
  sqlite3_stmt *st = NULL;
  sqlite3_prepare_v2(db, "SELECT id, sender_display FROM messages ORDER BY id", -1, &st, NULL);
  int n = 0;
  while (sqlite3_step(st) == SQLITE_ROW && n < ROWS) {
    uint8_t k[512];
    int32_t kl;
    key_of(sv, (const char *) sqlite3_column_text(st, 1), k, &kl);
    if (kl > (int32_t) sizeof nk[n].key) {
      fprintf(stderr, "FAIL: key %d B exceeds slot\n", kl);
      exit(1);
    }
    nk[n].id = sqlite3_column_int64(st, 0);
    memcpy(nk[n].key, k, kl);
    nk[n].klen = kl;
    n++;
  }
  sqlite3_finalize(st);
  return nk;
}

int main(void) {
  printf("SQLite %s (bundled, from target/) · ICU %s\n", sqlite3_libversion(), U_ICU_VERSION);

  UErrorCode ec = U_ZERO_ERROR;
  UCollator *en = ucol_open("en", &ec), *sv = ucol_open("sv", &ec);
  if (U_FAILURE(ec)) {
    fprintf(stderr, "FAIL ucol_open\n");
    return 1;
  }

  long long before[TOPN], after[TOPN], mid[TOPN];
  int nb = 0, na = 0, nm = 0;

  /* endpoints */
  sqlite3 *db = fresh(en);
  printf("%d messages, %lld memberships (%.2f per message), recompute en -> sv, chunk %d\n\n",
         ROWS, memberships, (double) memberships / ROWS, CHUNK);
  top_mailbox(db, "sender_sort_key_a", before, &nb);
  NewKey *nk = compute_all(db, sv);
  run(db, "BEGIN;");
  sqlite3_stmt *u1 = NULL, *u2 = NULL;
  sqlite3_prepare_v2(db, "UPDATE messages SET sender_sort_key_b = ?2 WHERE id = ?1", -1, &u1,
                     NULL);
  sqlite3_prepare_v2(db, "UPDATE message_mailboxes SET sender_sort_key_b = ?2"
                         " WHERE message_id = ?1",
                     -1, &u2, NULL);
  for (int i = 0; i < ROWS; i++) {
    sqlite3_bind_int64(u1, 1, nk[i].id);
    sqlite3_bind_blob(u1, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
    sqlite3_step(u1);
    sqlite3_reset(u1);
    sqlite3_bind_int64(u2, 1, nk[i].id);
    sqlite3_bind_blob(u2, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
    sqlite3_step(u2);
    sqlite3_reset(u2);
  }
  sqlite3_finalize(u1);
  sqlite3_finalize(u2);
  run(db, "COMMIT;");
  top_mailbox(db, "sender_sort_key_b", after, &na);
  free(nk);
  sqlite3_close(db);
  if (nb != TOPN || na != TOPN || same(before, after, TOPN)) {
    printf("✗ en and sv give the same top-30 in mailbox %d — nothing below is observable.\n",
           TARGET_MAILBOX);
    return 1;
  }
  printf("✓ endpoints differ in mailbox %d, so a partial recompute is observable\n\n",
         TARGET_MAILBOX);

  printf("  %-30s %9s %11s %11s  %s\n", "schedule", "total", "exclusive", "peak WAL",
         "reader mid-flight");

  /* ---- F1: one transaction over both tables ---------------------------- */
  {
    db = fresh(en);
    sqlite3 *rd = NULL;
    sqlite3_open(DBPATH, &rd);
    run(rd, "PRAGMA busy_timeout = 5000;");
    nk = compute_all(db, sv);
    double t = now_ms();
    run(db, "BEGIN IMMEDIATE;");
    double x = now_ms();
    long long peak = 0;
    sqlite3_prepare_v2(db, "UPDATE messages SET sender_sort_key_a = ?2 WHERE id = ?1", -1, &u1,
                       NULL);
    sqlite3_prepare_v2(db, "UPDATE message_mailboxes SET sender_sort_key_a = ?2"
                           " WHERE message_id = ?1",
                       -1, &u2, NULL);
    for (int i = 0; i < ROWS; i++) {
      sqlite3_bind_int64(u1, 1, nk[i].id);
      sqlite3_bind_blob(u1, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
      sqlite3_step(u1);
      sqlite3_reset(u1);
      sqlite3_bind_int64(u2, 1, nk[i].id);
      sqlite3_bind_blob(u2, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
      sqlite3_step(u2);
      sqlite3_reset(u2);
      if (i == ROWS / 2) top_mailbox(rd, "sender_sort_key_a", mid, &nm);
      if ((i & 8191) == 0 && wal_bytes() > peak) peak = wal_bytes();
    }
    sqlite3_finalize(u1);
    sqlite3_finalize(u2);
    double excl = now_ms() - x;
    run(db, "COMMIT;");
    if (wal_bytes() > peak) peak = wal_bytes();
    printf("  %-30s %8.0fms %10.0fms %10.1fMB  %s\n", "F1 one transaction, both tables",
           now_ms() - t, excl, peak / 1048576.0,
           same(mid, before, TOPN) ? "OLD order, intact" : "NEITHER");
    free(nk);
    sqlite3_close(rd);
    sqlite3_close(db);
  }

  /* ---- F5: shadow column, chunked, then flip ---------------------------- */
  {
    db = fresh(en);
    sqlite3 *rd = NULL;
    sqlite3_open(DBPATH, &rd);
    run(rd, "PRAGMA busy_timeout = 5000;");
    run(db, "CREATE TABLE collation_state(id INTEGER PRIMARY KEY CHECK(id=1),"
            " active_key TEXT NOT NULL CHECK(active_key IN ('a','b')));");
    run(db, "INSERT INTO collation_state VALUES(1,'a');");
    nk = compute_all(db, sv);
    double t = now_ms(), excl_max = 0;
    long long peak = 0;
    sqlite3_prepare_v2(db, "UPDATE messages SET sender_sort_key_b = ?2 WHERE id = ?1", -1, &u1,
                       NULL);
    sqlite3_prepare_v2(db, "UPDATE message_mailboxes SET sender_sort_key_b = ?2"
                           " WHERE message_id = ?1",
                       -1, &u2, NULL);
    for (int i = 0; i < ROWS; i++) {
      if (i % CHUNK == 0) run(db, "BEGIN IMMEDIATE;");
      sqlite3_bind_int64(u1, 1, nk[i].id);
      sqlite3_bind_blob(u1, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
      sqlite3_step(u1);
      sqlite3_reset(u1);
      sqlite3_bind_int64(u2, 1, nk[i].id);
      sqlite3_bind_blob(u2, 2, nk[i].key, nk[i].klen, SQLITE_TRANSIENT);
      sqlite3_step(u2);
      sqlite3_reset(u2);
      if (i % CHUNK == CHUNK - 1) {
        double x = now_ms();
        run(db, "COMMIT;");
        if (now_ms() - x > excl_max) excl_max = now_ms() - x;
        if (wal_bytes() > peak) peak = wal_bytes();
        if (i == ROWS / 2 - 1) top_mailbox(rd, "sender_sort_key_a", mid, &nm);
      }
    }
    sqlite3_finalize(u1);
    sqlite3_finalize(u2);
    double x = now_ms();
    run(db, "BEGIN IMMEDIATE;");
    run(db, "UPDATE collation_state SET active_key = 'b';");
    run(db, "COMMIT;");
    double flip = now_ms() - x;
    if (flip > excl_max) excl_max = flip;
    if (wal_bytes() > peak) peak = wal_bytes();
    printf("  %-30s %8.0fms %10.0fms %10.1fMB  %s\n", "F5 shadow column + flip",
           now_ms() - t, excl_max, peak / 1048576.0,
           same(mid, before, TOPN) ? "OLD order, intact" : "NEITHER");
    printf("  %-30s %9s %10.3fms %11s (the flip alone)\n", "", "", flip, "");
    long long fin[TOPN];
    int nf = 0;
    top_mailbox(db, "sender_sort_key_b", fin, &nf);
    int ok = same(fin, after, TOPN);
    printf("  %-30s %9s %11s %11s after flip: %s\n", "", "", "", "",
           ok ? "the NEW order ✓" : "✗ NOT the new order");
    printf("\n  rows rewritten: %d in messages + %lld in message_mailboxes = %lld\n", ROWS,
           memberships, ROWS + memberships);
    free(nk);
    sqlite3_close(rd);
    sqlite3_close(db);
    if (!ok) return 1; /* a publish that does not publish must not exit 0 */
  }
  ucol_close(en);
  ucol_close(sv);
  return 0;
}
