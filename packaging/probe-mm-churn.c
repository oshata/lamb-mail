/* What does carrying list columns into `message_mailboxes` cost on WRITE?
 *
 * offset-mailbox-2026-08-13.md settled the read side: ordering a mailbox by
 * sender or by date needs the ordering column IN `message_mailboxes`, or every
 * page pays 32-140 ms. It left the write side explicitly unmeasured —
 *
 *     "Deletion and move churn. Carrying key and date into message_mailboxes
 *      means a message moving mailbox rewrites entries in more b-trees.
 *      Unmeasured."
 *
 * — and that is the half the open decision in HANDOFF actually turns on. Reads
 * say "carry them". This asks what the bill is, because a mail client writes
 * constantly: sync inserts, moves, deletes, and — uniquely to this design — a
 * FULL RECOMPUTE whenever the locale or the bundled ICU version changes.
 *
 * Three index sets on the same fixture, each built from scratch so no operation
 * is measured on a table another operation already warmed:
 *
 *   A  06 §3 as written — `idx_msg_mailbox_date ON message_mailboxes(mailbox_id)`
 *      and nothing else. The baseline the decision would move away from.
 *   B  A + the sender index (mailbox_id, sender_sort_key, sender_display,
 *      message_id). What the sender decision alone costs.
 *   C  B + the date index (mailbox_id, date_received, message_id). What
 *      "message_mailboxes is the list-query table" costs.
 *
 * ⚠ The comparison is only honest if the three sets really differ, so the probe
 * requires the database to GROW from A to B to C and fails if it does not — an
 * index that was never created costs nothing to maintain, and would look like a
 * free feature.
 *
 * Build and run exactly like the other probes — bundled SQLite out of the build
 * tree, ICU out of the AppDir:
 *
 *   docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 bash -c '
 *     L=/work/dist/Lm-mail.AppDir/usr/lib
 *     A=$(find /work/target -name libsqlite3.a -path "*release*" | head -1)
 *     gcc -O2 -o /tmp/churn packaging/probe-mm-churn.c "$A" \
 *         -L"$L" -licui18n -licuuc -licudata -Wl,-rpath,"$L" -lpthread -ldl -lm
 *     /tmp/churn' */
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
extern long long sqlite3_column_int64(sqlite3_stmt *, int);
extern const char *sqlite3_libversion(void);
extern const char *sqlite3_errmsg(sqlite3 *);

#define SQLITE_OK 0
#define SQLITE_ROW 100
#define SQLITE_DONE 101
#define SQLITE_TRANSIENT ((void (*)(void *)) - 1)

#define ROWS 200000
#define INGEST 20000 /* a sync batch */
#define MOVES 5000
#define DELETES 5000
#define DBPATH "/tmp/mm-churn-probe.db"

static uint64_t rs = 0x9E3779B97F4A7C15ULL;
static uint32_t rnd(uint32_t b) {
  rs ^= rs << 13;
  rs ^= rs >> 7;
  rs ^= rs << 17;
  return (uint32_t) (rs % b);
}
static const char *GIVEN[] = {"Alex",  "Łukasz", "Ana",   "Émile", "Ivan",   "Zoe",
                              "Ökonom", "Ærik",  "Søren",  "Mária", "Dmitri", "Yuki",
                              "Aisha", "Nguyễn", "Björn", "Chloé", "Ştefan", "Ana-María"};
static const char *SURNAME[] = {"Rivera",    "Śmigiel",  "Kowalczyk", "Dubois",   "Petrov",
                                "Lindqvist", "Hoffmann", "O'Sullivan", "Nakamura", "Rossi",
                                "Fernández", "Novák",    "Þórsdóttir", "Kaya",     "Andersen"};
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
  if (sqlite3_prepare_v2(db, sql, -1, &st, NULL) != SQLITE_OK) {
    fprintf(stderr, "FAIL prepare [%.70s]: %s\n", sql, sqlite3_errmsg(db));
    exit(1);
  }
  long long v = -1;
  if (sqlite3_step(st) == SQLITE_ROW) v = sqlite3_column_int64(st, 0);
  sqlite3_finalize(st);
  return v;
}
static long long db_bytes(sqlite3 *db) {
  return scalar(db, "PRAGMA page_count") * scalar(db, "PRAGMA page_size");
}

/* One measured configuration. */
typedef struct {
  const char *name;
  int sender_index;
  int date_index;
  double ingest, move, del, recompute;
  long long bytes;
} Result;

static UCollator *coll;

static void sort_key_for(const char *display, uint8_t *key, int32_t *klen) {
  UErrorCode ec = U_ZERO_ERROR;
  UChar u[256];
  int32_t ulen = 0;
  u_strFromUTF8(u, 256, &ulen, display, -1, &ec);
  *klen = ucol_getSortKey(coll, u, ulen, key, 512);
  if (*klen <= 0) {
    fprintf(stderr, "FAIL sort key\n");
    exit(1);
  }
}

static void build(sqlite3 *db, int first_id, int count) {
  sqlite3_stmt *im = NULL, *ix = NULL;
  sqlite3_prepare_v2(db,
                     "INSERT INTO messages(id,sender_display,sender_sort_key,subject,"
                     "date_received) VALUES(?,?,?,?,?)",
                     -1, &im, NULL);
  sqlite3_prepare_v2(db,
                     "INSERT INTO message_mailboxes(message_id,mailbox_id,sender_sort_key,"
                     "sender_display,date_received) VALUES(?,?,?,?,?)",
                     -1, &ix, NULL);
  for (int i = first_id; i < first_id + count; i++) {
    char name[128], addr[128], subject[128];
    snprintf(name, sizeof name, "%s %s", GIVEN[rnd(NG)], SURNAME[rnd(NS)]);
    snprintf(addr, sizeof addr, "user%u@example%u.com", rnd(90000) + 10000, rnd(400));
    snprintf(subject, sizeof subject, "Re: thread %u", rnd(50000));
    const char *display = (rnd(100) < 15) ? addr : name;
    uint8_t key[512];
    int32_t klen;
    sort_key_for(display, key, &klen);
    long long recv = 1700000000LL + (long long) (i / 7) * 60;

    sqlite3_bind_int64(im, 1, i);
    sqlite3_bind_text(im, 2, display, -1, SQLITE_TRANSIENT);
    sqlite3_bind_blob(im, 3, key, klen, SQLITE_TRANSIENT);
    sqlite3_bind_text(im, 4, subject, -1, SQLITE_TRANSIENT);
    sqlite3_bind_int64(im, 5, recv);
    if (sqlite3_step(im) != SQLITE_DONE) {
      fprintf(stderr, "FAIL msg insert: %s\n", sqlite3_errmsg(db));
      exit(1);
    }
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
      sqlite3_bind_blob(ix, 3, key, klen, SQLITE_TRANSIENT);
      sqlite3_bind_text(ix, 4, display, -1, SQLITE_TRANSIENT);
      sqlite3_bind_int64(ix, 5, recv);
      if (sqlite3_step(ix) != SQLITE_DONE) {
        fprintf(stderr, "FAIL mm insert: %s\n", sqlite3_errmsg(db));
        exit(1);
      }
      sqlite3_reset(ix);
    }
  }
  sqlite3_finalize(im);
  sqlite3_finalize(ix);
}

static Result measure(const char *name, int sender_index, int date_index) {
  Result r = {name, sender_index, date_index, 0, 0, 0, 0, 0};
  remove(DBPATH);
  remove("/tmp/mm-churn-probe.db-wal");
  remove("/tmp/mm-churn-probe.db-shm");
  sqlite3 *db = NULL;
  sqlite3_open(DBPATH, &db);
  run(db, "PRAGMA journal_mode = WAL;");
  run(db,
      "PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;"
      "PRAGMA cache_size = -64000; PRAGMA mmap_size = 268435456; PRAGMA temp_store = MEMORY;"
      "PRAGMA auto_vacuum = INCREMENTAL; PRAGMA wal_autocheckpoint = 4000;");
  run(db,
      "CREATE TABLE messages(id INTEGER PRIMARY KEY, sender_display TEXT NOT NULL,"
      " sender_sort_key BLOB, subject TEXT, date_received INTEGER NOT NULL);"
      "CREATE TABLE message_mailboxes(message_id INTEGER NOT NULL, mailbox_id INTEGER NOT NULL,"
      " sender_sort_key BLOB, sender_display TEXT, date_received INTEGER,"
      " PRIMARY KEY(message_id, mailbox_id));");

  rs = 0x9E3779B97F4A7C15ULL; /* same fixture for every configuration */
  run(db, "BEGIN;");
  build(db, 1, ROWS);
  run(db, "COMMIT;");

  /* 06 §3's own index is present in every configuration — it is not what is
   * under test. */
  run(db, "CREATE INDEX idx_msg_mailbox_date ON message_mailboxes(mailbox_id);");
  run(db, "CREATE INDEX idx_msg_sender_sort ON messages(sender_sort_key, sender_display, id);");
  if (sender_index)
    run(db,
        "CREATE INDEX idx_mm_sender ON message_mailboxes"
        "(mailbox_id, sender_sort_key, sender_display, message_id);");
  if (date_index)
    run(db, "CREATE INDEX idx_mm_date ON message_mailboxes(mailbox_id, date_received, "
            "message_id);");

  /* 1. A sync batch. */
  double t = now_ms();
  run(db, "BEGIN;");
  build(db, ROWS + 1, INGEST);
  run(db, "COMMIT;");
  r.ingest = now_ms() - t;

  /* 2. Moves — an app UPDATEs mailbox_id rather than delete-and-insert. */
  sqlite3_stmt *mv = NULL;
  sqlite3_prepare_v2(db,
                     "UPDATE message_mailboxes SET mailbox_id = ?2"
                     " WHERE message_id = ?1 AND mailbox_id = 1",
                     -1, &mv, NULL);
  t = now_ms();
  run(db, "BEGIN;");
  for (int i = 0; i < MOVES; i++) {
    sqlite3_bind_int64(mv, 1, 1 + (long long) rnd(ROWS));
    sqlite3_bind_int(mv, 2, 2);
    sqlite3_step(mv);
    sqlite3_reset(mv);
  }
  run(db, "COMMIT;");
  r.move = now_ms() - t;
  sqlite3_finalize(mv);

  /* 3. Deletes, both tables — no ON DELETE CASCADE here, so it is explicit. */
  sqlite3_stmt *d1 = NULL, *d2 = NULL;
  sqlite3_prepare_v2(db, "DELETE FROM message_mailboxes WHERE message_id = ?1", -1, &d1, NULL);
  sqlite3_prepare_v2(db, "DELETE FROM messages WHERE id = ?1", -1, &d2, NULL);
  t = now_ms();
  run(db, "BEGIN;");
  for (int i = 0; i < DELETES; i++) {
    long long id = 1 + (long long) rnd(ROWS);
    sqlite3_bind_int64(d1, 1, id);
    sqlite3_step(d1);
    sqlite3_reset(d1);
    sqlite3_bind_int64(d2, 1, id);
    sqlite3_step(d2);
    sqlite3_reset(d2);
  }
  run(db, "COMMIT;");
  r.del = now_ms() - t;
  sqlite3_finalize(d1);
  sqlite3_finalize(d2);

  /* 4. The locale/ICU recompute. This is the operation the sender decision
   *    INVENTED — nothing else in the schema has one. Every key in both tables
   *    is rewritten, and every index built on one is rebuilt with it. */
  t = now_ms();
  run(db, "BEGIN;");
  run(db, "UPDATE messages SET sender_sort_key = sender_sort_key;");
  run(db, "UPDATE message_mailboxes SET sender_sort_key = sender_sort_key;");
  run(db, "COMMIT;");
  r.recompute = now_ms() - t;

  r.bytes = db_bytes(db);
  sqlite3_close(db);
  return r;
}

int main(void) {
  printf("SQLite %s (bundled, from target/) · ICU %s\n", sqlite3_libversion(), U_ICU_VERSION);
  printf("%d messages, then a %d-message sync batch, %d moves, %d deletes, "
         "one full recompute\n\n",
         ROWS, INGEST, MOVES, DELETES);

  UErrorCode ec = U_ZERO_ERROR;
  coll = ucol_open("en", &ec);
  if (U_FAILURE(ec)) {
    fprintf(stderr, "FAIL ucol_open\n");
    return 1;
  }

  Result a = measure("A  06 §3 as written", 0, 0);
  Result b = measure("B  + sender index", 1, 0);
  Result c = measure("C  + date index", 1, 1);

  printf("  %-22s %9s %9s %9s %11s %9s\n", "config", "ingest", "moves", "deletes", "recompute",
         "db size");
  Result *all[3] = {&a, &b, &c};
  for (int i = 0; i < 3; i++) {
    Result *x = all[i];
    printf("  %-22s %8.0fms %8.0fms %8.0fms %10.0fms %8.1fMB\n", x->name, x->ingest, x->move,
           x->del, x->recompute, x->bytes / 1048576.0);
  }

  printf("\n  relative to A: ingest %.2fx / %.2fx · moves %.2fx / %.2fx · "
         "deletes %.2fx / %.2fx · size %.2fx / %.2fx\n",
         b.ingest / a.ingest, c.ingest / a.ingest, b.move / a.move, c.move / a.move,
         b.del / a.del, c.del / a.del, (double) b.bytes / a.bytes, (double) c.bytes / a.bytes);

  printf("\nControls\n");
  /* An index that was never created costs nothing to maintain and would read as
   * a free feature. Require the database to actually grow. */
  int grew = (b.bytes > a.bytes) && (c.bytes > b.bytes);
  printf("  %s the configurations really differ: %.1f < %.1f < %.1f MB\n", grew ? "✓" : "✗",
         a.bytes / 1048576.0, b.bytes / 1048576.0, c.bytes / 1048576.0);
  if (!grew) {
    printf("\n  ✗ An index under test was not created, so its maintenance cost was "
           "never paid.\n    Every ratio above would understate it. Stopping.\n");
    return 1;
  }
  printf("  · A carries no list index on message_mailboxes and therefore cannot serve\n"
         "    the read side at all — it is the write-cost baseline, not an option.\n");

  ucol_close(coll);
  return 0;
}
