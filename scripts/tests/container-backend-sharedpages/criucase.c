// Cases a share-pages restore must get right; see criu.sh. Run as:
//   criucase tree DIR   parent + forked child sharing a 64 MiB mapping; the
//                       child drops its first half (MADV_DONTNEED) and
//                       writes every 7th page of the second half
//   criucase rwx DIR    one process with a 64 MiB read-write-execute
//                       mapping whose first bytes are code
//   criucase adjacent DIR  two adjacent 48 MiB mappings (read-write, then
//                       read-only), so their pages are one run in the dump
//   criucase holes DIR  one 64 MiB mapping with every 128th page never
//                       touched; SIGUSR2 rewrites every 1000th page (sent
//                       between a pre-dump and the dump, those pages are
//                       the only ones the dump itself holds)
//   criucase chain DIR  a 64 MiB mapping dumped and restored generation after
//                       generation (run as a PID namespace's init):
//                       SIGUSR2 starts a generation, rewriting every page
//                       p with p % 50 == generation; SIGWINCH forks a kid
//                       that copies the mapping to its own and rewrites
//                       its pages p % 50 == 49; SIGALRM
//                       probes MADV_DONTNEED on the mapping (logs
//                       "guard <errno> intact|changed|zero") and on a small
//                       private anonymous one ("anon zero|data")
//   criucase gaps DIR   one 64 MiB mapping; SIGUSR2 rewrites the first 32 of
//                       every 128 pages. Without root mapping this leaves
//                       96-page runs and 32-page gaps; SIGALRM probes
//                       MADV_DONTNEED on a gap page ("gap zero|data <errno>")
//                       and on a mapped page ("run intact|zero <errno>")
// SIGUSR1 makes every process check its memory and append
// "<role> ok|bad <n>" to DIR/log; "<role> ready <pid>" is logged first.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define PAGES 16384 /* 64 MiB */
#define WORDS 512

static const char *dir, *role;
static uint64_t *mem;
static volatile sig_atomic_t asked;
static volatile sig_atomic_t rewrite;
static int rewritten;
static volatile sig_atomic_t spawn, probe;
static int generation, kid, fork_generation;
static uint64_t *inherited;
static unsigned char *small;

static uint64_t pattern(size_t p) { return p * 0x9e3779b97f4a7c15ull + 7; }

static void say(const char *what, long n) {
    char path[512];
    snprintf(path, sizeof path, "%s/log", dir);
    int fd = open(path, O_WRONLY | O_APPEND | O_CREAT, 0644);
    dprintf(fd, "%s %s %ld\n", role, what, n);
    close(fd);
}

static void on_usr1(int sig) { (void)sig; asked = 1; }
static void on_usr2(int sig) { (void)sig; rewrite = 1; }
static void on_winch(int sig) { (void)sig; spawn = 1; }
static void on_alrm(int sig) { (void)sig; probe = 1; }

/* What page p of the chain's mapping should hold in this process. */
static uint64_t chain_expected(size_t p) {
    if (kid && p % 50 == 49) return ~pattern(p);
    if (p % 50 >= 1 && (int)(p % 50) <= generation) return ~pattern(p) ^ (p % 50);
    return pattern(p);
}

static int chain_check(int unused) {
    (void)unused;
    long bad = 0;
    for (size_t p = 0; p < PAGES; p++)
        if (mem[p * WORDS] != chain_expected(p) || mem[p * WORDS + WORDS - 1] != chain_expected(p)) bad++;
    /* The kid's mapping inherited from its parent, as it was at the fork. */
    if (kid) {
        int k = kid, g = generation;
        kid = 0;
        generation = fork_generation;
        for (size_t p = 0; p < PAGES; p++)
            if (inherited[p * WORDS] != chain_expected(p)) bad++;
        kid = k;
        generation = g;
    }
    return (int)bad;
}

static void chain_step(void) {
    if (rewrite) {
        generation++;
        for (size_t p = generation; p < PAGES; p += 50)
            for (size_t w = 0; w < WORDS; w++) mem[p * WORDS + w] = ~pattern(p) ^ generation;
        rewrite = 0;
        say("rewrote", generation);
    }
    if (spawn) {
        spawn = 0;
        pid_t pid = fork();
        if (pid == 0) {
            role = "kid";
            kid = 1;
            /*
             * Its own copy at a new address: a VMA the parent also has is
             * restored as inherited, by copying (see criu.sh).
             */
            uint64_t *own = mmap(0, PAGES * 4096ul, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
            if (own == MAP_FAILED) _exit(1);
            memcpy(own, mem, PAGES * 4096ul);
            inherited = mem;
            fork_generation = generation;
            mem = own;
            for (size_t p = 49; p < PAGES; p += 50)
                for (size_t w = 0; w < WORDS; w++) mem[p * WORDS + w] = ~pattern(p);
            say("ready", (long)getpid());
        }
    }
    if (probe) {
        probe = 0;
        /* Page 100 is never rewritten (100 % 50 == 0). */
        int r = madvise((char *)mem + 100 * 4096ul, 4096, MADV_DONTNEED);
        int err = r ? errno : 0;
        say(mem[100 * WORDS] == pattern(100) ? "guard-intact" : mem[100 * WORDS] == 0 ? "guard-zero" : "guard-changed", err);
        int ret = madvise(small, 4096, MADV_DONTNEED);
        say(small[0] == 0 ? "anon-zero" : "anon-data", ret ? errno : 0);
    }
}

/* What page p of the tree's mapping should hold in this process. */
static uint64_t tree_expected(size_t p, int child) {
    if (!child) return pattern(p);
    if (p < PAGES / 2) return 0;
    if ((p - PAGES / 2) % 7 == 0) return ~pattern(p);
    return pattern(p);
}

static long check_tree(int child) {
    long bad = 0;
    for (size_t p = 0; p < PAGES; p++)
        if (mem[p * WORDS] != tree_expected(p, child) || mem[p * WORDS + WORDS - 1] != (tree_expected(p, child) ? tree_expected(p, child) : 0))
            bad++;
    return bad;
}

/* mov eax, 42; ret */
static const unsigned char code[] = {0xb8, 0x2a, 0x00, 0x00, 0x00, 0xc3};

static long check_rwx(void) {
    long bad = 0;
    for (size_t p = 1; p < PAGES; p++)
        if (mem[p * WORDS] != pattern(p)) bad++;
    int (*fn)(void) = (int (*)(void))(void *)mem;
    return bad + (fn() == 42 ? 0 : 1000000);
}

static int chain_check(int unused);
static void chain_step(void);

static int gaps_rewritten;

static uint64_t gaps_expected(size_t p) {
    return gaps_rewritten && p % 128 < 32 ? ~pattern(p) : pattern(p);
}

static int gaps_check(int unused) {
    (void)unused;
    long bad = 0;
    for (size_t p = 0; p < PAGES; p++)
        if (mem[p * WORDS] != gaps_expected(p) || mem[p * WORDS + WORDS - 1] != gaps_expected(p)) bad++;
    return (int)bad;
}

static void gaps_step(void) {
    if (rewrite) {
        rewrite = 0;
        for (size_t p = 0; p < PAGES; p++)
            if (p % 128 < 32)
                for (size_t w = 0; w < WORDS; w++) mem[p * WORDS + w] = ~pattern(p);
        gaps_rewritten = 1;
        say("rewrote", 1);
    }
    if (probe) {
        probe = 0;
        /* Page 5 is in a rewritten gap, page 40 in a run of the dump. */
        int r = madvise((char *)mem + 5 * 4096ul, 4096, MADV_DONTNEED);
        say(mem[5 * WORDS] == 0 ? "gap-zero" : "gap-data", r ? errno : 0);
        /* From gap page 31 into the run at page 32: refused as a whole. */
        r = madvise((char *)mem + 31 * 4096ul, 2 * 4096, MADV_DONTNEED);
        say(mem[32 * WORDS] != pattern(32) ? "straddle-zero" :
            mem[31 * WORDS] != ~pattern(31) ? "straddle-gap-zero" : "straddle-intact",
            r ? errno : 0);
        r = madvise((char *)mem + 40 * 4096ul, 4096, MADV_DONTNEED);
        say(mem[40 * WORDS] == pattern(40) ? "run-intact" : "run-zero", r ? errno : 0);
    }
}

static void serve(int (*check)(int), int arg) {
    int null = open("/dev/null", O_RDWR);
    dup2(null, 0); dup2(null, 1); dup2(null, 2); close(null);
    signal(SIGUSR1, on_usr1);
    signal(SIGUSR2, on_usr2);
    signal(SIGWINCH, on_winch);
    signal(SIGALRM, on_alrm);
    say("ready", (long)getpid());
    for (;;) {
        pause();
        if (check == chain_check || check == gaps_check) {
            if (check == chain_check)
                chain_step();
            else
                gaps_step();
            if (asked) {
                long bad = check(arg);
                say(bad ? "bad" : "ok", bad);
                asked = 0;
            }
            continue;
        }
        if (rewrite) {
            for (size_t p = 1; p < PAGES; p += 1000)
                for (size_t w = 0; w < WORDS; w++) mem[p * WORDS + w] = ~pattern(p);
            rewritten = 1;
            rewrite = 0;
            say("rewrote", 0);
        }
        if (asked) {
            long bad = check(arg);
            say(bad ? "bad" : "ok", bad);
            asked = 0;
        }
    }
}

static int tree_check(int child) { return (int)check_tree(child); }
static int rwx_check(int unused) { (void)unused; return (int)check_rwx(); }

#define ADJ_PAGES 12288 /* 48 MiB each */

static int adjacent_check(int unused) {
    (void)unused;
    long bad = 0;
    for (size_t p = 0; p < 2 * ADJ_PAGES; p++)
        for (size_t w = 0; w < WORDS; w += 128)
            if (mem[p * WORDS + w] != pattern(p)) {
                bad++;
                break;
            }
    return (int)bad;
}

static uint64_t holes_expected(size_t p) {
    if (p % 128 == 0) return 0;
    if (rewritten && p % 1000 == 1) return ~pattern(p);
    return pattern(p);
}

static int holes_check(int unused) {
    (void)unused;
    long bad = 0;
    for (size_t p = 0; p < PAGES; p++)
        for (size_t w = 0; w < WORDS; w += 128)
            if (mem[p * WORDS + w] != holes_expected(p)) {
                bad++;
                break;
            }
    return (int)bad;
}


static void fill(size_t p) {
    for (size_t w = 0; w < WORDS; w++) mem[p * WORDS + w] = pattern(p);
}

int main(int argc, char **argv) {
    if (argc != 3) return 2;
    dir = argv[2];
    if (!strcmp(argv[1], "rwx")) {
        role = "rwx";
        mem = mmap(0, PAGES * 4096ul, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (mem == MAP_FAILED) return 1;
        for (size_t p = 0; p < PAGES; p++) fill(p);
        memcpy(mem, code, sizeof code);
        serve(rwx_check, 0);
    }
    if (!strcmp(argv[1], "adjacent")) {
        role = "adjacent";
        mem = mmap(0, 2 * ADJ_PAGES * 4096ul, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (mem == MAP_FAILED) return 1;
        for (size_t p = 0; p < 2 * ADJ_PAGES; p++) fill(p);
        /* Two VMAs, back to back. */
        if (mprotect(mem + ADJ_PAGES * WORDS, ADJ_PAGES * 4096ul, PROT_READ)) return 1;
        serve(adjacent_check, 0);
    }
    if (!strcmp(argv[1], "gaps")) {
        role = "gaps";
        mem = mmap(0, PAGES * 4096ul, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (mem == MAP_FAILED) return 1;
        for (size_t p = 0; p < PAGES; p++) fill(p);
        serve(gaps_check, 0);
    }
    if (!strcmp(argv[1], "chain")) {
        role = "chain";
        /* Kids that exit go at once, freeing their pids for reuse. */
        signal(SIGCHLD, SIG_IGN);
        mem = mmap(0, PAGES * 4096ul, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        /* Keep the sub-threshold anonymous range separate even if the
         * kernel places it next to the large mapping. */
        small = mmap(0, 18 * 4096ul, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (mem == MAP_FAILED || small == MAP_FAILED) return 1;
        small += 4096;
        if (mprotect(small, 16 * 4096ul, PROT_READ | PROT_WRITE)) return 1;
        for (size_t p = 0; p < PAGES; p++) fill(p);
        memset(small, 0xab, 16 * 4096ul);
        serve(chain_check, 0);
    }
    if (!strcmp(argv[1], "holes")) {
        role = "holes";
        mem = mmap(0, PAGES * 4096ul, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (mem == MAP_FAILED) return 1;
        for (size_t p = 0; p < PAGES; p++)
            if (p % 128) fill(p);
        serve(holes_check, 0);
    }
    mem = mmap(0, PAGES * 4096ul, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mem == MAP_FAILED) return 1;
    for (size_t p = 0; p < PAGES; p++) fill(p);
    pid_t pid = fork();
    if (pid < 0) return 1;
    if (pid == 0) {
        role = "child";
        madvise(mem, PAGES / 2 * 4096ul, MADV_DONTNEED);
        for (size_t p = PAGES / 2; p < PAGES; p += 7)
            for (size_t w = 0; w < WORDS; w++) mem[p * WORDS + w] = ~pattern(p);
        serve(tree_check, 1);
    }
    role = "parent";
    serve(tree_check, 0);
}
