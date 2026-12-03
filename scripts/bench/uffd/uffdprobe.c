/*
 * Week-1 check 1: can a sandbox's processes create a userfaultfd?
 *
 * CRIU's lazy restore (--lazy-pages) has the restored task create the
 * userfaultfd and hand it to the lazy-pages daemon. A restored sandbox's
 * tasks are in the sandbox's user namespace, without CAP_SYS_PTRACE in the
 * initial one: whether that works depends on vm.unprivileged_userfaultfd
 * and on UFFD_USER_MODE_ONLY (5.11+), which CRIU does not use (faults from
 * the kernel, e.g. a read(2) into a lazy page, must be served too).
 *
 *   gcc -O2 -o uffdprobe uffdprobe.c
 *   ./uffdprobe                     # as is (root in the dev container)
 *   unshare -Ur ./uffdprobe         # in a new user namespace, as a sandbox
 *
 * Prints one line per flavour: "plain ok|EPERM|..." and "user-mode-only ...",
 * then the sysctl.
 */
#include <errno.h>
#include <fcntl.h>
#include <linux/userfaultfd.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#include <unistd.h>

#ifndef UFFD_USER_MODE_ONLY
#define UFFD_USER_MODE_ONLY 1
#endif

static void probe(const char *name, int flags)
{
	int fd = syscall(SYS_userfaultfd, O_CLOEXEC | flags);

	if (fd < 0) {
		printf("%-15s %s\n", name, strerror(errno));
		return;
	}
	struct uffdio_api api = { .api = UFFD_API, .features = 0 };
	if (ioctl(fd, UFFDIO_API, &api))
		printf("%-15s created; UFFDIO_API: %s\n", name, strerror(errno));
	else
		printf("%-15s ok (features %#llx)\n", name, (unsigned long long)api.features);
	close(fd);
}

int main(void)
{
	char buf[16] = "?";
	FILE *f = fopen("/proc/sys/vm/unprivileged_userfaultfd", "r");

	probe("plain", 0);
	probe("user-mode-only", UFFD_USER_MODE_ONLY);
	if (f) {
		if (!fgets(buf, sizeof(buf), f))
			strcpy(buf, "?\n");
		fclose(f);
	}
	printf("vm.unprivileged_userfaultfd = %s", buf);
	return 0;
}
