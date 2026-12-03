// Holds MIB MiB of a known pattern in one anonymous mapping, for checking
// what a restore does with it. Run as: pattern DIR MIB. Signals:
//   SIGUSR1  verify every page          -> "<label> verify ok|bad N"
//   SIGUSR2  write every 10th page      -> "<label> wrote N"
//   SIGHUP   write every page           -> "<label> wrote N"
//   SIGWINCH write every 100th page     -> "<label> wrote N" (pages the
//            10% write also writes, with the same value)
//   SIGALRM  write page 1, MADV_DONTNEED it, read it back
//            -> "<label> dontneed zero|snapshot|other", or
//               "<label> dontneed refused <errno>" if madvise failed and
//               the page kept what was written
//   SIGURG   write page 0, MADV_DONTNEED from the untouched page before
//            the pattern through page 0
//            -> "<label> straddle zero|snapshot|other", or
//               "<label> straddle refused <errno>"
// The label comes from DIR/label at each signal; lines are appended to
// DIR/log. The first line is "ready <pid>".
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

static const char *dir;
static uint64_t *mem;
static size_t pages;
static volatile sig_atomic_t pending;

static uint64_t expected(size_t page, size_t word) { return (page * 0x9e3779b97f4a7c15ull + 1) ^ word; }

static void log_line(const char *what, long n) {
    char path[512], label[64] = "?";
    snprintf(path, sizeof path, "%s/label", dir);
    int fd = open(path, O_RDONLY);
    if (fd >= 0) {
        ssize_t r = read(fd, label, sizeof label - 1);
        if (r > 0) label[r] = 0;
        close(fd);
    }
    label[strcspn(label, "\n")] = 0;
    snprintf(path, sizeof path, "%s/log", dir);
    fd = open(path, O_WRONLY | O_APPEND | O_CREAT, 0644);
    dprintf(fd, "%s %s %ld\n", label, what, n);
    close(fd);
}

static void on_signal(int sig) { pending = sig; }

static void write_every(size_t step) {
    for (size_t p = 0; p < pages; p += step) mem[p * 512] = 0xdeadbeef;
    log_line("wrote", (long)((pages + step - 1) / step));
}

int main(int argc, char **argv) {
    if (argc != 3) return 2;
    dir = argv[1];
    pages = strtoul(argv[2], 0, 10) << 8;
    /* A page never touched before the pattern: a dump has none of it. */
    uint64_t *base = mmap(0, (pages + 1) * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (base == MAP_FAILED) return 1;
    mem = base + 512;
    for (size_t p = 0; p < pages; p++)
        for (size_t w = 0; w < 512; w++) mem[p * 512 + w] = expected(p, w);
    int null = open("/dev/null", O_RDWR);
    dup2(null, 0);
    dup2(null, 1);
    dup2(null, 2);
    close(null);
    signal(SIGUSR1, on_signal);
    signal(SIGUSR2, on_signal);
    signal(SIGHUP, on_signal);
    signal(SIGALRM, on_signal);
    signal(SIGWINCH, on_signal);
    signal(SIGURG, on_signal);
    log_line("ready", (long)getpid());
    for (;;) {
        pause();
        switch (pending) {
        case SIGUSR1: {
            long bad = 0;
            for (size_t p = 0; p < pages; p++)
                for (size_t w = 0; w < 512; w += 64)
                    if (mem[p * 512 + w] != expected(p, w)) {
                        bad++;
                        break;
                    }
            log_line(bad ? "verify bad" : "verify ok", bad);
            break;
        }
        case SIGUSR2: write_every(10); break;
        case SIGHUP: write_every(1); break;
        case SIGWINCH: write_every(100); break;
        case SIGALRM: {
            uint64_t *page = mem + 512;
            page[0] = 0x1234;
            if (madvise(page, 4096, MADV_DONTNEED)) {
                long err = errno;
                log_line(page[0] == 0x1234 ? "dontneed refused" : "dontneed other", err);
                break;
            }
            const char *what = page[0] == 0 ? "dontneed zero"
                               : page[0] == expected(1, 0) ? "dontneed snapshot"
                                                           : "dontneed other";
            log_line(what, 0);
            break;
        }
        case SIGURG: {
            /* From the untouched page before the pattern into its first. */
            mem[0] = 0x5678;
            if (madvise(mem - 512, 2 * 4096, MADV_DONTNEED)) {
                long err = errno;
                log_line(mem[0] == 0x5678 ? "straddle refused" : "straddle other", err);
                break;
            }
            log_line(mem[0] == 0 ? "straddle zero"
                     : mem[0] == expected(0, 0) ? "straddle snapshot"
                                                : "straddle other",
                     0);
            break;
        }
        }
        pending = 0;
    }
}
