/* How much does `LIMIT/OFFSET` actually cost at depth, on the sender sort index?
 *
 * This is the measurement gate attached to sub-decision 3 in
 * docs/spike/sender-sort-key-2026-08-13.md. That decision picked `LIMIT/OFFSET`
 * over keyset pagination for a specific reason — 03 §5 specifies fixed row
 * heights "so scroll position math is exact", which means a proportional
 * scrollbar over the whole mailbox, so the virtualiser asks for *rows
 * 120000-120030* and keyset has no key to seek from at an arbitrary offset.
 *
 * The sentence that decision has to survive is the one this project does not
 * accept without a number:
 *
 *     "LIMIT/OFFSET over a 200k-row mailbox degrades as the offset grows"
 *
 * Degrades by how much? If a deep page costs 2 ms the decision stands and the
 * sparse-anchor table is machinery nobody needs. If it costs 200 ms the list
 * stutters on every scrollbar drag and the decision has to be revisited BEFORE
 * the DDL lands, which is the whole point of measuring now.
 *
 * ## Why this links the SQLite out of target/, not the host's libsqlite3
 *
 * `rusqlite` is `bundled`: the shipped binary compiles its own SQLite from the
 * `libsqlite3-sys` amalgamation, with that crate's compile-time options. The
 * host's `sqlite3` is a different build of a different version with different
 * options. Measuring on it would be a PROXY, and this project has been bitten by
 * exactly that shape twice — `/proc/sys/user/max_user_namespaces` reading
 * "permitted" while `bwrap` failed anyway (ADR-0008 M7), and two findings that
 * reasoned about ICU data instead of listing it (Finding 15). So this links
 * the `libsqlite3.a` that libsqlite3-sys built into the target tree — the exact
 * object the app links. (The build line below finds it; it is not spelled out
 * here because the glob would close this comment.)
 *
 * There is no `sqlite3.h` in the build tree — `bindgen` consumed it from crate
 * source that a `--rm` container does not keep — so the handful of C entry
 * points used here are declared by hand below. That is a feature: the list is
 * explicit about what this probe touches.
 *
 * ICU comes from the AppDir for the same reason it does in probe-sortkey.c.
 *
 * ## What makes this able to fail
 *
 * A benchmark that cannot report a bad number is worth as much as a check that
 * cannot go red, so three controls run alongside the sweep:
 *
 *   C1  EXPLAIN QUERY PLAN on both queries. If the plan contains "USE TEMP
 *       B-TREE FOR ORDER BY", the numbers are the cost of SORTING 200k rows and
 *       not of walking an index, and every figure below is meaningless. Printed,
 *       and checked.
 *   C2  The same deep query with the index DROPPED. It must be dramatically
 *       slower. If it is not, the index was never being used and C1 lied.
 *   C3  The keyset query — the shape sub-decision 3 rejected — at the same
 *       depths. This is what OFFSET is being paid FOR, so the cost of OFFSET is
 *       only meaningful next to it.
 *
 * ⚠ Build and run in the pinned container, from the repo root, with a built
 * AppDir and a built target/ tree:
 *
 *   docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 bash -c '
 *     L=/work/dist/Lm-mail.AppDir/usr/lib
 *     A=$(find /work/target -name libsqlite3.a -path "*release*" | head -1)
 *     gcc -O2 -o /tmp/off packaging/probe-offset.c "$A" \
 *         -L"$L" -licui18n -licuuc -licudata -Wl,-rpath,"$L" \
 *         -lpthread -ldl -lm
 *     /tmp/off'
 *
 * ⚠ "Cold" here means a fresh SQLite PAGE CACHE (the database is closed and
 * reopened), not a cold OS page cache — dropping that needs privileges this
 * container does not have. So the cold column is an UNDER-estimate of a real
 * first-scroll-after-launch, and it is labelled as one rather than presented as
 * the worst case. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <stdint.h>
#include <unicode/ucol.h>
#include <unicode/ustring.h>
#include <unicode/uvernum.h>

/* --- the bundled SQLite's C API, declared by hand (see header) ------------ */
typedef struct sqlite3 sqlite3;
typedef struct sqlite3_stmt sqlite3_stmt;
extern int sqlite3_open(const char *, sqlite3 **);
extern int sqlite3_close(sqlite3 *);
extern int sqlite3_exec(sqlite3 *, const char *, int (*)(void *, int, char **, char **),
                        void *, char **);
extern int sqlite3_prepare_v2(sqlite3 *, const char *, int, sqlite3_stmt **, const char **);
extern int sqlite3_step(sqlite3_stmt *);
extern int sqlite3_reset(sqlite3_stmt *);
extern int sqlite3_finalize(sqlite3_stmt *);
extern int sqlite3_bind_int(sqlite3_stmt *, int, int);
extern int sqlite3_bind_int64(sqlite3_stmt *, int, long long);
extern int sqlite3_bind_text(sqlite3_stmt *, int, const char *, int, void (*)(void *));
extern int sqlite3_bind_blob(sqlite3_stmt *, int, const void *, int, void (*)(void *));
extern const unsigned char *sqlite3_column_text(sqlite3_stmt *, int);
extern const void *sqlite3_column_blob(sqlite3_stmt *, int);
extern int sqlite3_column_bytes(sqlite3_stmt *, int);
extern long long sqlite3_column_int64(sqlite3_stmt *, int);
extern const char *sqlite3_libversion(void);
extern const char *sqlite3_errmsg(sqlite3 *);

#define SQLITE_OK 0
#define SQLITE_ROW 100
#define SQLITE_DONE 101
#define SQLITE_TRANSIENT ((void (*)(void *)) - 1)

#define ROWS 200000
#define PAGE 30 /* 03 §5: the virtualiser renders ~30 DOM rows */
#define REPS 5
#define DBPATH "/tmp/offset-probe.db"

static const char *DEPTHS_LABEL[] = {"0", "1k", "10k", "50k", "100k", "150k", "199,970"};
static const int DEPTHS[] = {0, 1000, 10000, 50000, 100000, 150000, ROWS - PAGE};
#define NDEPTHS ((int) (sizeof(DEPTHS) / sizeof(DEPTHS[0])))

/* ⚠ Deterministic. A benchmark seeded from the clock cannot be compared with
 * itself next month, and the whole point of a recorded number is that a later
 * run can contradict it. */
static uint64_t rng_state = 0x9E3779B97F4A7C15ULL;
static uint32_t rnd(uint32_t bound) {
  rng_state ^= rng_state << 13;
  rng_state ^= rng_state >> 7;
  rng_state ^= rng_state << 17;
  return (uint32_t) (rng_state % bound);
}

/* Names across several scripts and lengths, because the walk cost depends on
 * the LENGTH DISTRIBUTION of the keys, and an all-ASCII fixture would make the
 * index denser than a real mailbox's. */
static const char *GIVEN[] = {"Alex",  "Łukasz",  "Ana",   "Émile",  "Ivan",   "Zoe",
                              "Ökonom", "Ærik",   "Søren",  "Mária",  "Dmitri", "Yuki",
                              "Aisha", "Nguyễn", "Björn", "Chloé",  "Ştefan", "Ana-María"};
static const char *SURNAME[] = {"Rivera",    "Śmigiel",   "Kowalczyk", "Dubois",  "Petrov",
                                "Lindqvist", "Hoffmann",  "O'Sullivan", "Nakamura", "Rossi",
                                "Fernández", "Novák",     "Þórsdóttir", "Kaya",    "Andersen"};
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

static void must(sqlite3 *db, int rc, const char *what) {
  if (rc != SQLITE_OK && rc != SQLITE_DONE && rc != SQLITE_ROW) {
    fprintf(stderr, "FAIL %s: %s\n", what, sqlite3_errmsg(db));
    exit(1);
  }
}

static void run(sqlite3 *db, const char *sql) {
  char *err = NULL;
  if (sqlite3_exec(db, sql, NULL, NULL, &err) != SQLITE_OK) {
    fprintf(stderr, "FAIL exec [%s]: %s\n", sql, err ? err : "?");
    exit(1);
  }
}

/* The pragma set lm-store applies, read back the same way it does. A database
 * measured under different pragmas is a different database — `cache_size` in
 * particular decides whether a 200k index walk touches disk at all. */
static void pragmas(sqlite3 *db) {
  run(db, "PRAGMA journal_mode = WAL;");
  run(db,
      "PRAGMA synchronous = NORMAL;"
      "PRAGMA foreign_keys = ON;"
      "PRAGMA busy_timeout = 5000;"
      "PRAGMA cache_size = -64000;"
      "PRAGMA mmap_size = 268435456;"
      "PRAGMA temp_store = MEMORY;"
      "PRAGMA auto_vacuum = INCREMENTAL;"
      "PRAGMA wal_autocheckpoint = 4000;");
}

static void explain(sqlite3 *db, const char *label, const char *sql) {
  char buf[1024];
  snprintf(buf, sizeof buf, "EXPLAIN QUERY PLAN %s", sql);
  sqlite3_stmt *st = NULL;
  must(db, sqlite3_prepare_v2(db, buf, -1, &st, NULL), "prepare explain");
  printf("  %-10s ", label);
  int temp_btree = 0, first = 1;
  while (sqlite3_step(st) == SQLITE_ROW) {
    const unsigned char *d = sqlite3_column_text(st, 3);
    if (!d) continue;
    if (strstr((const char *) d, "TEMP B-TREE")) temp_btree = 1;
    printf("%s%s", first ? "" : " | ", d);
    first = 0;
  }
  sqlite3_finalize(st);
  printf("\n");
  if (temp_btree) {
    printf("\n  ✗ C1 FAILED: the plan sorts into a temp b-tree. Every number "
           "below would be\n    the cost of sorting 200k rows, not of walking "
           "an index. Stopping.\n");
    exit(1);
  }
}

/* Median of REPS runs. Median rather than min: the question is what a scrollbar
 * drag costs, not what it costs on the luckiest attempt. */
static double timed(sqlite3 *db, const char *sql, int depth, int reps) {
  double t[16];
  for (int i = 0; i < reps; i++) {
    sqlite3_stmt *st = NULL;
    must(db, sqlite3_prepare_v2(db, sql, -1, &st, NULL), "prepare timed");
    if (depth >= 0) sqlite3_bind_int(st, 1, depth);
    double t0 = now_ms();
    int rows = 0;
    while (sqlite3_step(st) == SQLITE_ROW) rows++;
    t[i] = now_ms() - t0;
    sqlite3_finalize(st);
    if (rows != PAGE) {
      fprintf(stderr, "FAIL: expected %d rows at depth %d, got %d\n", PAGE, depth, rows);
      exit(1);
    }
  }
  qsort(t, reps, sizeof(double), cmp_double);
  return t[reps / 2];
}

int main(void) {
  printf("SQLite %s (bundled, from target/) · ICU %s\n\n", sqlite3_libversion(), U_ICU_VERSION);

  remove(DBPATH);
  remove("/tmp/offset-probe.db-wal");
  remove("/tmp/offset-probe.db-shm");

  sqlite3 *db = NULL;
  must(db, sqlite3_open(DBPATH, &db), "open");
  pragmas(db);

  /* The decided shape from sub-decision 1: sender_name stays faithful to the
   * header and nullable; sender_display is what the UI shows and what the key
   * is built from. */
  run(db,
      "CREATE TABLE messages ("
      "  id INTEGER PRIMARY KEY,"
      "  sender_name TEXT,"
      "  sender_addr TEXT,"
      "  sender_display TEXT NOT NULL,"
      "  sender_sort_key BLOB,"
      "  subject TEXT,"
      "  date_received INTEGER NOT NULL);");

  UErrorCode ec = U_ZERO_ERROR;
  UCollator *coll = ucol_open("en", &ec); /* explicit locale, per probe-sortkey.c */
  if (U_FAILURE(ec)) {
    fprintf(stderr, "FAIL ucol_open: %s\n", u_errorName(ec));
    return 1;
  }

  printf("Building %d rows…\n", ROWS);
  double t0 = now_ms();
  run(db, "BEGIN;");
  sqlite3_stmt *ins = NULL;
  must(db,
       sqlite3_prepare_v2(db,
                          "INSERT INTO messages(id, sender_name, sender_addr,"
                          " sender_display, sender_sort_key, subject, date_received)"
                          " VALUES(?,?,?,?,?,?,?)",
                          -1, &ins, NULL),
       "prepare insert");

  long long keybytes = 0, dispbytes = 0;
  int no_display_name = 0;
  for (int i = 1; i <= ROWS; i++) {
    char name[128], addr[128], subject[128];
    snprintf(name, sizeof name, "%s %s", GIVEN[rnd(NGIVEN)], SURNAME[rnd(NSURNAME)]);
    snprintf(addr, sizeof addr, "user%u@example%u.com", rnd(90000) + 10000, rnd(400));
    snprintf(subject, sizeof subject, "Re: thread %u about the quarterly thing", rnd(50000));

    /* ~15% of real mail carries no display name. Sub-decision 1: sender_name
     * stays NULL there, and sender_display falls back to the address — which is
     * exactly the row that a collapse-into-sender_name design could not tell
     * apart from a sender whose display name IS an address. */
    int anonymous = (rnd(100) < 15);
    const char *display = anonymous ? addr : name;

    UChar u[256];
    int32_t ulen = 0;
    u_strFromUTF8(u, 256, &ulen, display, -1, &ec);
    if (U_FAILURE(ec)) {
      fprintf(stderr, "FAIL u_strFromUTF8: %s\n", u_errorName(ec));
      return 1;
    }
    uint8_t key[512];
    int32_t klen = ucol_getSortKey(coll, u, ulen, key, sizeof key);
    if (klen <= 0 || klen > (int32_t) sizeof key) {
      fprintf(stderr, "FAIL ucol_getSortKey len=%d\n", klen);
      return 1;
    }
    keybytes += klen;
    dispbytes += (long long) strlen(display);
    no_display_name += anonymous;

    sqlite3_bind_int64(ins, 1, i);
    if (anonymous) {
      sqlite3_bind_text(ins, 2, NULL, -1, SQLITE_TRANSIENT); /* NULL sender_name */
    } else {
      sqlite3_bind_text(ins, 2, name, -1, SQLITE_TRANSIENT);
    }
    sqlite3_bind_text(ins, 3, addr, -1, SQLITE_TRANSIENT);
    sqlite3_bind_text(ins, 4, display, -1, SQLITE_TRANSIENT);
    sqlite3_bind_blob(ins, 5, key, klen, SQLITE_TRANSIENT);
    sqlite3_bind_text(ins, 6, subject, -1, SQLITE_TRANSIENT);
    sqlite3_bind_int64(ins, 7, 1700000000LL + i);
    if (sqlite3_step(ins) != SQLITE_DONE) must(db, 1, "insert step");
    sqlite3_reset(ins);
  }
  sqlite3_finalize(ins);
  run(db, "COMMIT;");
  printf("  %.0f ms · mean key %.1f B over mean display %.1f B (%.2fx) · "
         "%d rows (%.0f%%) with no display name\n",
         now_ms() - t0, (double) keybytes / ROWS, (double) dispbytes / ROWS,
         (double) keybytes / (double) dispbytes, no_display_name,
         100.0 * no_display_name / ROWS);

  t0 = now_ms();
  run(db, "CREATE INDEX idx_msg_sender_sort ON messages(sender_sort_key, sender_display, id);");
  printf("  index built in %.0f ms\n\n", now_ms() - t0);

  const char *Q_COVER = "SELECT id, sender_display FROM messages"
                        " ORDER BY sender_sort_key, sender_display, id LIMIT 30 OFFSET ?";
  const char *Q_REAL = "SELECT id, sender_display, subject, date_received FROM messages"
                       " ORDER BY sender_sort_key, sender_display, id LIMIT 30 OFFSET ?";

  printf("C1 — query plans (must not sort into a temp b-tree)\n");
  explain(db, "covering", Q_COVER);
  explain(db, "realistic", Q_REAL);
  printf("\n");

  printf("OFFSET depth, median of %d, ms\n", REPS);
  printf("  %-10s  %10s  %10s  %10s\n", "depth", "covering", "realistic", "keyset");
  double worst_real = 0;
  for (int d = 0; d < NDEPTHS; d++) {
    double cover = timed(db, Q_COVER, DEPTHS[d], REPS);
    double real = timed(db, Q_REAL, DEPTHS[d], REPS);
    if (real > worst_real) worst_real = real;

    /* C3 — the shape sub-decision 3 rejected, at the same depth. Seek from the
     * row that OFFSET would have landed on, so the two answer the same question. */
    sqlite3_stmt *at = NULL;
    must(db,
         sqlite3_prepare_v2(db,
                            "SELECT sender_sort_key, sender_display, id FROM messages"
                            " ORDER BY sender_sort_key, sender_display, id LIMIT 1 OFFSET ?",
                            -1, &at, NULL),
         "prepare anchor");
    sqlite3_bind_int(at, 1, DEPTHS[d]);
    double keyset = -1;
    if (sqlite3_step(at) == SQLITE_ROW) {
      int klen = sqlite3_column_bytes(at, 0);
      uint8_t kbuf[512];
      memcpy(kbuf, sqlite3_column_blob(at, 0), klen);
      char dbuf[256];
      snprintf(dbuf, sizeof dbuf, "%s", (const char *) sqlite3_column_text(at, 1));
      long long aid = sqlite3_column_int64(at, 2);

      double t[16];
      for (int i = 0; i < REPS; i++) {
        sqlite3_stmt *ks = NULL;
        must(db,
             sqlite3_prepare_v2(db,
                                "SELECT id, sender_display FROM messages"
                                " WHERE (sender_sort_key, sender_display, id) >= (?,?,?)"
                                " ORDER BY sender_sort_key, sender_display, id LIMIT 30",
                                -1, &ks, NULL),
             "prepare keyset");
        sqlite3_bind_blob(ks, 1, kbuf, klen, SQLITE_TRANSIENT);
        sqlite3_bind_text(ks, 2, dbuf, -1, SQLITE_TRANSIENT);
        sqlite3_bind_int64(ks, 3, aid);
        double k0 = now_ms();
        int rows = 0;
        while (sqlite3_step(ks) == SQLITE_ROW) rows++;
        t[i] = now_ms() - k0;
        sqlite3_finalize(ks);
      }
      qsort(t, REPS, sizeof(double), cmp_double);
      keyset = t[REPS / 2];
    }
    sqlite3_finalize(at);

    printf("  %-10s  %10.3f  %10.3f  %10.3f\n", DEPTHS_LABEL[d], cover, real, keyset);
  }

  printf("\nC2 — the same deep query with the index dropped\n");
  double with_index = timed(db, Q_COVER, 100000, REPS);
  run(db, "DROP INDEX idx_msg_sender_sort;");
  double without = timed(db, Q_COVER, 100000, REPS);
  run(db, "CREATE INDEX idx_msg_sender_sort ON messages(sender_sort_key, sender_display, id);");
  printf("  depth 100k: %.3f ms with index, %.3f ms without (%.0fx)\n", with_index, without,
         without / with_index);
  if (without < with_index * 5) {
    printf("  ✗ C2 FAILED: dropping the index barely changed the cost, so the "
           "index was not\n    what the sweep measured. Every number above is "
           "suspect.\n");
    return 1;
  }
  printf("  ✓ C2: the index is what the sweep measured.\n");

  /* Cold-ish: reopen so SQLite's page cache starts empty. See the header for
   * why this is an under-estimate rather than a worst case. */
  sqlite3_close(db);
  db = NULL;
  must(db, sqlite3_open(DBPATH, &db), "reopen");
  pragmas(db);
  printf("\nFresh page cache (first query after open, single run, ms)\n");
  printf("  %-10s  %10s\n", "depth", "realistic");
  for (int d = 0; d < NDEPTHS; d++) {
    sqlite3_close(db);
    db = NULL;
    sqlite3_open(DBPATH, &db);
    pragmas(db);
    printf("  %-10s  %10.3f\n", DEPTHS_LABEL[d], timed(db, Q_REAL, DEPTHS[d], 1));
  }

  ucol_close(coll);
  sqlite3_close(db);
  printf("\nWorst warm realistic page: %.3f ms at 200k rows.\n", worst_real);
  return 0;
}
