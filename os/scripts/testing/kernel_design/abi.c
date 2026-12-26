#define _GNU_SOURCE
#include "check.h"
#include <fcntl.h>
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/timerfd.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <netinet/in.h>
#include <time.h>
#include <unistd.h>

_Static_assert(sizeof(struct timespec) == 16, "LP64 timespec");
_Static_assert(sizeof(struct itimerspec) == 32, "LP64 itimerspec");
_Static_assert(sizeof(struct iovec) == 16, "LP64 iovec");
_Static_assert(sizeof(siginfo_t) == 128, "LP64 siginfo");

static void check_page_boundary(size_t page) {
    char *buf = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE,
                     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(buf != MAP_FAILED);
    struct timespec *ts = (void *)(buf + page - 8);
    CHECK(syscall(SYS_clock_gettime, CLOCK_MONOTONIC, ts) == 0);
    CHECK(ts->tv_sec >= 0 && ts->tv_nsec >= 0 && ts->tv_nsec < 1000000000L);
    *ts = (struct timespec){0};
    CHECK(syscall(SYS_nanosleep, ts, NULL) == 0);
    CHECK(mprotect(buf + page, page, PROT_NONE) == 0);
    CHECK(syscall(SYS_nanosleep, ts, NULL) == -1 && errno == EFAULT);
    CHECK(syscall(SYS_clock_gettime, CLOCK_MONOTONIC, ts) == -1 && errno == EFAULT);
    CHECK(syscall(SYS_clock_gettime, CLOCK_MONOTONIC, (void *)UINTPTR_MAX) == -1 &&
          errno == EFAULT);

    /* A terminator in the last readable byte is enough. */
    char *path = buf + page - 2;
    memcpy(path, "/\0", 2);
    int root = openat(AT_FDCWD, path, O_RDONLY | O_DIRECTORY);
    CHECK(root >= 0 && close(root) == 0);
    path[1] = 'x';
    CHECK(openat(AT_FDCWD, path, O_RDONLY) == -1 && errno == EFAULT);
    CHECK(mprotect(buf, page, 0x8000) == -1 && errno == EINVAL);
    CHECK(munmap(buf, 2 * page) == 0);
}

/* LoongArch libc exposes prlimit64. WaterOS retains generic64 slot 164 too. */
#if defined(__loongarch__) && !defined(SYS_setrlimit)
#define SYS_setrlimit 164
#endif

static void check_time_and_limit_numbers(void) {
    struct timeval invalid = {.tv_usec = 1000000};
    CHECK(syscall(SYS_settimeofday, &invalid, NULL) == -1);
    CHECK(errno == EINVAL || errno == EPERM);
    CHECK(syscall(SYS_setrlimit, RLIMIT_NOFILE, NULL) == -1 && errno == EFAULT);
    struct rlimit current;
    CHECK(getrlimit(RLIMIT_NOFILE, &current) == 0);
    CHECK(syscall(SYS_setrlimit, RLIMIT_NOFILE, &current) == 0);
}

static void check_time_units(void) {
    struct timespec bad = {.tv_nsec = 1000000000L};
    CHECK(syscall(SYS_nanosleep, &bad, NULL) == -1 && errno == EINVAL);
    bad = (struct timespec){.tv_sec = -1};
    CHECK(syscall(SYS_nanosleep, &bad, NULL) == -1 && errno == EINVAL);
    struct itimerval us = {.it_value = {.tv_usec = 1000000}};
    CHECK(setitimer(ITIMER_REAL, &us, NULL) == -1 && errno == EINVAL);
    int fd = timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC);
    CHECK(fd >= 0);
    struct itimerspec ns = {.it_interval = {.tv_nsec = -1}};
    CHECK(timerfd_settime(fd, 0, &ns, NULL) == -1 && errno == EINVAL);
    CHECK(timerfd_gettime(fd, &ns) == 0);
    CHECK(!ns.it_interval.tv_sec && !ns.it_interval.tv_nsec &&
          !ns.it_value.tv_sec && !ns.it_value.tv_nsec);
    CHECK(close(fd) == 0);
}

static void check_vectors(void) {
    int fds[2];
    CHECK(pipe(fds) == 0);
    char bytes[] = "abcdef";
    struct iovec src[] = {{bytes, 2}, {bytes + 2, 4}};
    char out[6] = {0};
    struct iovec dst[] = {{out, 4}, {out + 4, 2}};
    CHECK(writev(fds[1], src, 2) == 6);
    CHECK(readv(fds[0], dst, 2) == 6 && !memcmp(out, bytes, 6));
    CHECK(close(fds[0]) == 0 && close(fds[1]) == 0);
}

static void check_address_length(void) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(fd >= 0);
    struct sockaddr_in addr = {.sin_family = AF_INET};
    CHECK(bind(fd, (struct sockaddr *)&addr, sizeof addr) == 0);
    memset(&addr, 0x55, sizeof addr);
    socklen_t len = sizeof(addr.sin_family);
    CHECK(getsockname(fd, (struct sockaddr *)&addr, &len) == 0);
    CHECK(len == sizeof addr && addr.sin_family == AF_INET && addr.sin_port == 0x5555);
    CHECK(close(fd) == 0);
}

static void check_child_info(void) {
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0)
        _exit(23);
    siginfo_t info;
    memset(&info, 0x55, sizeof info);
    CHECK(waitid(P_PID, (id_t)child, &info, WEXITED) == 0);
    CHECK(info.si_signo == SIGCHLD && info.si_code == CLD_EXITED);
    CHECK(info.si_pid == child && info.si_status == 23);
}

/* WaterOS extension. Only the child enters the irreversible restricted mode. */
static void check_restricted_calls(void) {
    CHECK(syscall(SYS_seccomp, 0x100, 1, 0) == -1 && errno == EINVAL);
    CHECK(syscall(SYS_seccomp, 0x101, 0, (void *)UINTPTR_MAX) == -1 && errno == EOPNOTSUPP);
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        int ok = syscall(SYS_seccomp, 0x100, 0, 0) == 0 &&
                 syscall(SYS_getpid) == -1 && errno == ENOSYS &&
                 syscall(SYS_write, -1, "", 1) == -1 && errno == EBADF;
        syscall(SYS_exit, ok ? 0 : 9);
        _exit(10);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    CHECK(syscall(SYS_getpid) > 0);
}

int main(void) {
    check_page_boundary((size_t)sysconf(_SC_PAGESIZE));
    check_time_and_limit_numbers();
    check_time_units();
    check_vectors();
    check_address_length();
    check_child_info();
    check_restricted_calls();
    return 0;
}
