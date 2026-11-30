// Tries what a container sandbox must not be able to do, and a few things it
// must, and prints one "<name> ok" or "<name> errno=<n>" line for each.
// `probe hog <MiB>` instead fills that much memory and sleeps, for a
// snapshot whose launches map it. Built static by isolation.sh and uploaded
// into the sandbox.
#define _GNU_SOURCE
#include <errno.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <unistd.h>

#ifndef AF_ALG
#define AF_ALG 38
#endif
#ifndef AF_VSOCK
#define AF_VSOCK 40
#endif
#ifndef AF_TIPC
#define AF_TIPC 30
#endif

static void report(const char *name, long ret)
{
	if (ret < 0)
		printf("%s errno=%d\n", name, errno);
	else
		printf("%s ok\n", name);
}

static void sock(const char *name, int family, int type)
{
	int fd = socket(family, type, 0);

	report(name, fd);
	if (fd >= 0)
		close(fd);
}

static int hog(size_t mib)
{
	size_t len = mib << 20;
	char *memory = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);

	if (memory == MAP_FAILED)
		return 1;
	for (size_t at = 0; at < len; at += 4096)
		memory[at] = (char)(at >> 12);
	for (;;)
		pause();
}

int main(int argc, char **argv)
{
	unsigned char params[120] = { 0 };

	if (argc == 3 && strcmp(argv[1], "hog") == 0)
		return hog(strtoul(argv[2], NULL, 10));

	report("io_uring_setup", syscall(__NR_io_uring_setup, 1, params));
	sock("socket_alg", AF_ALG, SOCK_SEQPACKET);
	sock("socket_vsock", AF_VSOCK, SOCK_STREAM);
	sock("socket_tipc", AF_TIPC, SOCK_RDM);
	sock("socket_inet", AF_INET, SOCK_STREAM);
	sock("socket_inet6", AF_INET6, SOCK_STREAM);
	sock("socket_unix", AF_UNIX, SOCK_STREAM);
	sock("socket_netlink", AF_NETLINK, SOCK_RAW);
	unlink("/tmp/probe-null");
	report("mknod", mknod("/tmp/probe-null", S_IFCHR | 0600, makedev(1, 3)));
	report("mount", mount("none", "/mnt", "tmpfs", 0, NULL));
	report("unshare_user", unshare(CLONE_NEWUSER));
	report("setuid_nobody", setuid(65534));
	return 0;
}
