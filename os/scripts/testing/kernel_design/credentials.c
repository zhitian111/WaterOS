#define _GNU_SOURCE
#include "check.h"
#include <fcntl.h>
#include <grp.h>
#include <stdint.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/sem.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

/* Some cross-libcs predate faccessat2 on the two generic64 targets. */
#ifndef SYS_faccessat2
#define SYS_faccessat2 439
#endif
#ifndef AT_EACCESS
#define AT_EACCESS 0x200
#endif
struct cap_header { uint32_t version; int32_t pid; };
struct cap_word { uint32_t effective, permitted, inheritable; };

static int exercise(const char *path, int fd, int with_group) {
    struct cap_header header = {0x20080522, 0};
    struct cap_word caps[2] = {{0}};
    const gid_t supplementary = 117;
    CHECK(syscall(SYS_capget, &header, caps) == 0);
    CHECK(header.pid == 0 && (caps[0].effective & (1u << 7)));
    CHECK(prctl(PR_CAPBSET_DROP, 25, 0, 0, 0) == 0);
    CHECK(prctl(PR_CAPBSET_READ, 25, 0, 0, 0) == 0);
    CHECK(syscall(SYS_capset, &header, caps) == -1 && errno == EPERM);
    CHECK(prctl(PR_SET_SECUREBITS, 1 << 4, 0, 0, 0) == 0);
    CHECK(prctl(PR_GET_KEEPCAPS, 0, 0, 0, 0) == 1);
    CHECK(prctl(PR_SET_KEEPCAPS, 0, 0, 0, 0) == 0);
    CHECK(prctl(PR_GET_SECUREBITS, 0, 0, 0, 0) == 0);
    CHECK(prctl(PR_SET_KEEPCAPS, 1, 0, 0, 0) == 0);
    CHECK(prctl(PR_GET_SECUREBITS, 0, 0, 0, 0) == (1 << 4));
    CHECK(prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0);
    CHECK(prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1);
    /* UID 0 without IPC_OWNER must obey the object's mode. */
    int sem = semget(IPC_PRIVATE, 1, IPC_CREAT);
    CHECK(sem >= 0 && semctl(sem, 0, GETVAL) == 0);
    CHECK(prctl(PR_CAPBSET_DROP, 15, 0, 0, 0) == 0);
    CHECK(semctl(sem, 0, GETVAL) == -1 && errno == EACCES);
    CHECK(semctl(sem, 0, IPC_RMID) == 0);
    CHECK(setgroups(with_group, &supplementary) == 0);
    CHECK(setgid(1000) == 0);
    CHECK(setresuid((uid_t)-1, 1000, (uid_t)-1) == 0);
    CHECK(getuid() == 0 && geteuid() == 1000);
    CHECK(syscall(SYS_faccessat, AT_FDCWD, path, W_OK) == 0);
    CHECK(syscall(SYS_faccessat2, AT_FDCWD, path, W_OK, AT_EACCESS) == -1 && errno == EACCES);
    CHECK(setresuid(1000, 1000, 1000) == 0);
    CHECK(syscall(SYS_capget, &header, caps) == 0);
    CHECK(caps[0].effective == 0 && (caps[0].permitted & (1u << 6)));
    CHECK(setuid(0) == -1 && errno == EPERM);
    CHECK(setgroups(0, NULL) == -1 && errno == EPERM);
    struct rlimit limit = {64, 64};
    CHECK(setrlimit(RLIMIT_NOFILE, &limit) == 0);
    limit.rlim_max = 65;
    CHECK(setrlimit(RLIMIT_NOFILE, &limit) == -1 && errno == EPERM);
    CHECK(fchmod(fd, 0666) == -1 && errno == EPERM);
    if (with_group) {
        CHECK(syscall(SYS_faccessat, AT_FDCWD, path, R_OK) == 0);
        int read_fd = open(path, O_RDONLY);
        CHECK(read_fd >= 0 && close(read_fd) == 0);
    } else {
        CHECK(syscall(SYS_faccessat, AT_FDCWD, path, R_OK) == -1 && errno == EACCES);
        CHECK(open(path, O_RDONLY) == -1 && errno == EACCES);
    }
    caps[0].effective = 1u << 6;
    CHECK(syscall(SYS_capset, &header, caps) == 0);
    CHECK(setgroups(0, NULL) == 0);
    CHECK(setuid(0) == -1 && errno == EPERM);
    return 0;
}

int main(void) {
    char path[] = "/tmp/cred-XXXXXX";
    int fd = mkstemp(path);
    CHECK(fd >= 0);
    CHECK(fchown(fd, 0, 117) == 0 && fchmod(fd, 0640) == 0);
    int failed = 0;
    for (int with_group = 0; with_group <= 1; ++with_group) {
        pid_t child = fork();
        CHECK(child >= 0);
        if (child == 0) {
            _exit(exercise(path, fd, with_group));
        }
        int status;
        CHECK(waitpid(child, &status, 0) == child);
        failed |= !WIFEXITED(status) || WEXITSTATUS(status) != 0;
        CHECK(getuid() == 0 && geteuid() == 0 && getgid() == 0);
        CHECK(prctl(PR_CAPBSET_READ, 25, 0, 0, 0) == 1);
        CHECK(prctl(PR_GET_KEEPCAPS, 0, 0, 0, 0) == 0);
        CHECK(prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 0);
    }
    CHECK(close(fd) == 0 && unlink(path) == 0);
    puts(failed ? "credentials FAIL" : "credentials PASS");
    return failed;
}
