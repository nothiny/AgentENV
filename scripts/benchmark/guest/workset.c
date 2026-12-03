// A working set whose every page can be checked, for the benchmark.
//
//   workset serve DIR MIB    hold MIB MiB of anonymous memory; each page's
//                            words derive from (page, version), versions are
//                            kept in a side array; pid goes to DIR/pid
//   workset ctl DIR CMD...   run CMD in the server above and print its answer
//
// Commands (one per ctl call, answered on one line):
//   verify               "ok PAGES" or "bad N"
//   touch                read every page: "touched PAGES"
//   write PERMILLE SEED  rewrite the pages p with hash(p, SEED) % 1000 <
//                        PERMILLE (new version): "wrote N"
//   stride K             rewrite every K-th page: "wrote N"
//   dontneed PAGE        write a marker into PAGE, MADV_DONTNEED it, read it:
//                        "refused ERRNO" | "zero" | "reread" | "other"; the page
//                        is then made what verify expects again
//   bench_madvise N      ns per MADV_DONTNEED on a page of the working set and
//                        on a private page: "shared_ns X private_ns Y"
//   pages                "pages PAGES"
// The working set survives a CRIU dump and restore, a fork child included:
// state lives in the process, not in DIR, except the pid and the mailbox.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define WORDS 512
#define PAGE 4096ul

static uint64_t *mem;
static uint8_t *ver;
static size_t pages;
static const char *dir;
static volatile sig_atomic_t pending;

static uint64_t word(size_t p, unsigned v, size_t w) {
    return (p * 0x9e3779b97f4a7c15ull + v * 0xbf58476d1ce4e5b9ull + 1) ^ (w * 0x94d049bb133111ebull);
}

static void fill(size_t p) {
    for (size_t w = 0; w < WORDS; w++) mem[p * WORDS + w] = word(p, ver[p], w);
}

static int page_ok(size_t p) {
    return mem[p * WORDS] == word(p, ver[p], 0) && mem[p * WORDS + 257] == word(p, ver[p], 257) &&
           mem[p * WORDS + WORDS - 1] == word(p, ver[p], WORDS - 1);
}

static uint64_t hash(uint64_t x) {
    x ^= x >> 33; x *= 0xff51afd7ed558ccdull; x ^= x >> 33; x *= 0xc4ceb9fe1a85ec53ull;
    return x ^ (x >> 33);
}

static double now_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e9 + t.tv_nsec;
}

static void path(char *out, size_t len, const char *name) { snprintf(out, len, "%s/%s", dir, name); }

static void answer(const char *seq, const char *fmt, ...) {
    char p[512], tmp[520], line[512];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    path(p, sizeof p, "answer");
    snprintf(tmp, sizeof tmp, "%s.tmp", p);
    FILE *f = fopen(tmp, "w");
    if (!f) return;
    fprintf(f, "%s %s\n", seq, line);
    fclose(f);
    rename(tmp, p);
}

static void run(char *cmd) {
    char *seq = strtok(cmd, " \n"), *op = strtok(NULL, " \n");
    if (!seq || !op) return;
    if (!strcmp(op, "verify")) {
        long bad = 0;
        for (size_t p = 0; p < pages; p++) bad += !page_ok(p);
        if (bad) answer(seq, "bad %ld", bad); else answer(seq, "ok %zu", pages);
    } else if (!strcmp(op, "fingerprint")) {
        uint64_t digest = 0;
        for (size_t p = 0; p < pages; p++)
            digest = hash(digest ^ mem[p * WORDS] ^ hash(p));
        answer(seq, "fingerprint %016llx", (unsigned long long)digest);
    } else if (!strcmp(op, "touch")) {
        volatile uint64_t s = 0;
        for (size_t p = 0; p < pages; p++) s += mem[p * WORDS];
        answer(seq, "touched %zu", pages);
    } else if (!strcmp(op, "write")) {
        char *a = strtok(NULL, " \n"), *b = strtok(NULL, " \n");
        unsigned permille = a ? atoi(a) : 0, seed = b ? atoi(b) : 0;
        size_t n = 0;
        for (size_t p = 0; p < pages; p++)
            if (hash(p * 1000003ull + seed) % 1000 < permille) { ver[p]++; fill(p); n++; }
        answer(seq, "wrote %zu", n);
    } else if (!strcmp(op, "stride")) {
        char *a = strtok(NULL, " \n");
        size_t k = a ? strtoul(a, 0, 10) : 1, n = 0;
        if (!k) k = 1;
        for (size_t p = 0; p < pages; p += k) { ver[p]++; fill(p); n++; }
        answer(seq, "wrote %zu", n);
    } else if (!strcmp(op, "dontneed")) {
        char *a = strtok(NULL, " \n");
        size_t p = a ? strtoul(a, 0, 10) % pages : 1;
        uint64_t *q = mem + p * WORDS, before = q[0];
        q[0] = 0x1234;
        int r = madvise(q, PAGE, MADV_DONTNEED), err = r ? errno : 0;
        const char *what = r ? (q[0] == 0x1234 ? "refused" : "other")
                         : q[0] == 0 ? "zero" : q[0] == before ? "reread" : "other";
        fill(p);
        if (r) answer(seq, "%s %d", what, err); else answer(seq, "%s", what);
    } else if (!strcmp(op, "bench_madvise")) {
        char *a = strtok(NULL, " \n");
        long n = a ? atol(a) : 1000;
        size_t p = pages / 2;
        double t0 = now_ns();
        for (long i = 0; i < n; i++) { mem[p * WORDS] = i; madvise(mem + p * WORDS, PAGE, MADV_DONTNEED); }
        double shared = (now_ns() - t0) / n;
        fill(p);
        char *priv = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        t0 = now_ns();
        for (long i = 0; i < n; i++) { priv[0] = i; madvise(priv, PAGE, MADV_DONTNEED); }
        double private = (now_ns() - t0) / n;
        munmap(priv, PAGE);
        answer(seq, "shared_ns %.0f private_ns %.0f", shared, private);
    } else if (!strcmp(op, "pages")) {
        answer(seq, "pages %zu", pages);
    } else {
        answer(seq, "error unknown-command");
    }
}

static void on_usr1(int sig) { (void)sig; pending = 1; }

static int serve(size_t mib) {
    pages = mib << 8;
    mem = mmap(0, pages * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    ver = calloc(pages, 1);
    if (mem == MAP_FAILED || !ver) return 1;
    for (size_t p = 0; p < pages; p++) fill(p);
    int null = open("/dev/null", O_RDWR);
    dup2(null, 0); dup2(null, 1); dup2(null, 2);
    signal(SIGUSR1, on_usr1);
    char p[512];
    path(p, sizeof p, "pid");
    FILE *f = fopen(p, "w");
    if (!f) return 1;
    fprintf(f, "%d\n", getpid());
    fclose(f);
    for (;;) {
        pause();
        if (!pending) continue;
        pending = 0;
        char cmd[512] = "";
        path(p, sizeof p, "cmd");
        f = fopen(p, "r");
        if (f) { if (!fgets(cmd, sizeof cmd, f)) cmd[0] = 0; fclose(f); }
        run(cmd);
    }
}

static int ctl(int argc, char **argv) {
    char p[512], tmp[520], cmd[512] = "", seq[32];
    snprintf(seq, sizeof seq, "%ld%06ld", (long)time(NULL), (long)(now_ns() / 1000) % 1000000);
    snprintf(cmd, sizeof cmd, "%s", seq);
    for (int i = 0; i < argc; i++) {
        strncat(cmd, " ", sizeof cmd - strlen(cmd) - 1);
        strncat(cmd, argv[i], sizeof cmd - strlen(cmd) - 1);
    }
    path(p, sizeof p, "pid");
    FILE *f = fopen(p, "r");
    int pid = 0;
    if (!f || fscanf(f, "%d", &pid) != 1) { fprintf(stderr, "no server\n"); return 2; }
    fclose(f);
    path(p, sizeof p, "cmd");
    snprintf(tmp, sizeof tmp, "%s.tmp", p);
    f = fopen(tmp, "w");
    if (!f) return 2;
    fprintf(f, "%s\n", cmd);
    fclose(f);
    rename(tmp, p);
    if (kill(pid, SIGUSR1)) { perror("kill"); return 2; }
    path(p, sizeof p, "answer");
    size_t len = strlen(seq);
    for (int i = 0; i < 60000; i++) {
        char line[512];
        f = fopen(p, "r");
        if (f) {
            int got = fgets(line, sizeof line, f) != NULL;
            fclose(f);
            if (got && !strncmp(line, seq, len) && line[len] == ' ') {
                fputs(line + len + 1, stdout);
                return 0;
            }
        }
        usleep(1000);
    }
    fprintf(stderr, "no answer\n");
    return 3;
}

int main(int argc, char **argv) {
    if (argc >= 4 && !strcmp(argv[1], "serve")) { dir = argv[2]; return serve(strtoul(argv[3], 0, 10)); }
    if (argc >= 4 && !strcmp(argv[1], "ctl")) { dir = argv[2]; return ctl(argc - 3, argv + 3); }
    fprintf(stderr, "usage: workset serve DIR MIB | workset ctl DIR CMD...\n");
    return 2;
}
