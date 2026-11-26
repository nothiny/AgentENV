// Cases a share-pages restore must get right; see criu.sh. Run as:
//   criucase tree DIR   parent + forked child sharing a 64 MiB mapping; the
//                       child drops its first half (MADV_DONTNEED) and
//                       writes every 7th page of the second half
//   criucase rwx DIR    one process with a 64 MiB read-write-execute
//                       mapping whose first bytes are code
// SIGUSR1 makes every process check its memory and append
// "<role> ok|bad <n>" to DIR/log; "<role> ready <pid>" is logged first.
#define _GNU_SOURCE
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

static uint64_t pattern(size_t p) { return p * 0x9e3779b97f4a7c15ull + 7; }

static void say(const char *what, long n) {
    char path[512];
    snprintf(path, sizeof path, "%s/log", dir);
    int fd = open(path, O_WRONLY | O_APPEND | O_CREAT, 0644);
    dprintf(fd, "%s %s %ld\n", role, what, n);
    close(fd);
}

static void on_usr1(int sig) { (void)sig; asked = 1; }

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

static void serve(int (*check)(int), int arg) {
    int null = open("/dev/null", O_RDWR);
    dup2(null, 0); dup2(null, 1); dup2(null, 2); close(null);
    signal(SIGUSR1, on_usr1);
    say("ready", (long)getpid());
    for (;;) {
        pause();
        if (asked) {
            long bad = check(arg);
            say(bad ? "bad" : "ok", bad);
            asked = 0;
        }
    }
}

static int tree_check(int child) { return (int)check_tree(child); }
static int rwx_check(int unused) { (void)unused; return (int)check_rwx(); }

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
