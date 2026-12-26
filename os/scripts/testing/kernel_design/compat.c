#define _GNU_SOURCE
#include "check.h"
#include <fcntl.h>
#include <sched.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

/* Run under the toolchain's own PT_INTERP. Exercise kernel entry points even
   when libc implements a wrapper locally or returns ENOSYS from a stub. */
static void check_scheduling(void) {
    struct sched_param param;
    int policy = syscall(SYS_sched_getscheduler, 0);
    CHECK(policy == SCHED_OTHER);
    CHECK(syscall(SYS_sched_getparam, 0, &param) == 0);
    CHECK(param.sched_priority == 0);
    CHECK(syscall(SYS_sched_setparam, 0, &param) == 0);
    CHECK(syscall(SYS_sched_setscheduler, 0, policy, &param) == 0);
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "dynamic")) {
        check_scheduling();
        return 0;
    }
    struct stat st;
    CHECK(stat("/glibc/sort.src", &st) == -1 && errno == ENOENT);
    CHECK(open("/glibc/sort.src", O_RDONLY) == -1 && errno == ENOENT);
    int fd = open("/musl/sort.src", O_RDONLY);
    char data[8];
    CHECK(fd >= 0 && read(fd, data, sizeof(data)) == 7);
    CHECK(!memcmp(data, "fixture", 7) && close(fd) == 0);
    execl("/glibc/plain", "plain", (char *)NULL);
    CHECK(errno == ENOEXEC);
    execl("/glibc/missing-loader", "missing-loader", (char *)NULL);
    CHECK(errno == ENOENT);
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        execl("/glibc/script", "replaced", "kept", (char *)NULL);
        _exit(99);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    return 0;
}
