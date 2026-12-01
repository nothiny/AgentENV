// Microbenchmarks run inside a sandbox; each prints one JSON object.
//   micro cpu SECONDS         single-thread integer work: iterations per second
//   micro syscall N           ns per getpid(2) (raw syscall)
//   micro mmap N              ns per mmap + touch + munmap of 64 KiB
//   micro fileio DIR MIB      sequential write+fsync and read MiB/s, then
//                             4 KiB random write+fsync ops/s for 3 s, in DIR
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static int cpu(double seconds) {
    uint64_t x = 88172645463325252ull, iters = 0;
    double start = now(), end = start + seconds;
    while (now() < end) {
        for (int i = 0; i < 100000; i++) { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x *= 0x2545f4914f6cdd1dull; }
        iters += 100000;
    }
    printf("{\"mode\":\"cpu\",\"iters_per_s\":%.0f,\"sink\":%llu}\n", iters / (now() - start),
           (unsigned long long)(x & 1));
    return 0;
}

static int sys(long n) {
    double t = now();
    for (long i = 0; i < n; i++) syscall(SYS_getpid);
    printf("{\"mode\":\"syscall\",\"ns\":%.1f}\n", (now() - t) * 1e9 / n);
    return 0;
}

static int map(long n) {
    double t = now();
    for (long i = 0; i < n; i++) {
        char *p = mmap(0, 65536, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (p == MAP_FAILED) return 1;
        for (int o = 0; o < 65536; o += 4096) p[o] = 1;
        munmap(p, 65536);
    }
    printf("{\"mode\":\"mmap\",\"ns\":%.1f}\n", (now() - t) * 1e9 / n);
    return 0;
}

static int fileio(const char *dir, long mib) {
    char path[512];
    snprintf(path, sizeof path, "%s/micro-fileio.bin", dir);
    char *buf = aligned_alloc(4096, 1 << 20);
    memset(buf, 0x5a, 1 << 20);
    int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0600);
    if (fd < 0) { perror("open"); return 1; }
    double t = now();
    for (long i = 0; i < mib; i++) if (write(fd, buf, 1 << 20) != 1 << 20) return 1;
    fsync(fd);
    double wr = mib / (now() - t);
    lseek(fd, 0, SEEK_SET);
    t = now();
    for (long i = 0; i < mib; i++) if (read(fd, buf, 1 << 20) != 1 << 20) return 1;
    double rd = mib / (now() - t);
    long ops = 0;
    uint64_t x = 1;
    t = now();
    while (now() - t < 3.0) {
        x = x * 6364136223846793005ull + 1;
        off_t off = (off_t)((x >> 20) % ((uint64_t)mib << 8)) * 4096;
        if (pwrite(fd, buf, 4096, off) != 4096) return 1;
        fdatasync(fd);
        ops++;
    }
    double rw = ops / (now() - t);
    close(fd);
    unlink(path);
    printf("{\"mode\":\"fileio\",\"seq_write_mib_s\":%.1f,\"seq_read_mib_s\":%.1f,\"rand_write_fsync_ops_s\":%.1f}\n",
           wr, rd, rw);
    return 0;
}

int main(int argc, char **argv) {
    if (argc >= 3 && !strcmp(argv[1], "cpu")) return cpu(atof(argv[2]));
    if (argc >= 3 && !strcmp(argv[1], "syscall")) return sys(atol(argv[2]));
    if (argc >= 3 && !strcmp(argv[1], "mmap")) return map(atol(argv[2]));
    if (argc >= 4 && !strcmp(argv[1], "fileio")) return fileio(argv[2], atol(argv[3]));
    fprintf(stderr, "usage: micro cpu S | syscall N | mmap N | fileio DIR MIB\n");
    return 2;
}
