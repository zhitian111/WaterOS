#define _GNU_SOURCE
#include "check.h"
#include <fcntl.h>
#include <sched.h>
#include <pthread.h>
#include <sys/sem.h>
#include <sys/resource.h>
#include <signal.h>
#include <stdint.h>
#include <string.h>
#include <sys/shm.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/times.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef CLONE_PIDFD
#define CLONE_PIDFD 0x00001000
#endif

static _Alignas(16) unsigned char stack[128 * 1024];
static volatile int visible;
static int descriptor;
static volatile int *segment;

static void reap(pid_t child) {
    int status = 0;
    CHECK(child > 0 && waitpid(child, &status, 0) == child && status == 0);
    CHECK(waitpid(child, &status, WNOHANG) == -1 && errno == ECHILD);
}

static int shared(void *arg) {
    if (arg) CHECK(unshare(CLONE_FILES | CLONE_FS) == 0);
    CHECK(close(descriptor) == 0);
    CHECK(chdir("/") == 0);
    CHECK(umask(0077) == 0022);
    CHECK(signal(SIGUSR1, SIG_IGN) != SIG_ERR);
    visible = 42;
    *segment += 1;
    return 0;
}

static void check_shared(int separate) {
    char path[128];
    CHECK(chdir("/glibc") == 0);
    umask(0022);
    signal(SIGUSR1, SIG_DFL);
    descriptor = open("/glibc/design_testcode.sh", O_RDONLY);
    CHECK(descriptor >= 0);
    visible = 0;
    int flags = CLONE_VM | CLONE_FILES | CLONE_FS | CLONE_SIGHAND | SIGCHLD;
    pid_t child = clone(shared, stack + sizeof stack, flags, (void *)(uintptr_t)separate);
    reap(child);
    CHECK(visible == 42);
    CHECK(signal(SIGUSR1, SIG_DFL) == SIG_IGN);
    CHECK(getcwd(path, sizeof path) && strcmp(path, separate ? "/glibc" : "/") == 0);
    CHECK(umask(0022) == (separate ? 0022 : 0077));
    if (separate) CHECK(close(descriptor) == 0);
    else CHECK(fcntl(descriptor, F_GETFD) == -1 && errno == EBADF);
}

static void check_rollback(void) {
    for (int i = 0; i < 8; ++i) {
        long result = syscall(SYS_clone, SIGCHLD | CLONE_PARENT_SETTID,
                              0, (void *)4096, 0, 0);
        if (result == 0) _exit(90);
        CHECK(result == -1 && errno == EFAULT);
    }
    CHECK(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
}

static void check_pidfd(void) {
    int candidate = dup(STDOUT_FILENO);
    CHECK(candidate >= 0 && close(candidate) == 0);
    for (int shared_files = 0; shared_files <= 1; ++shared_files) {
        int flags = CLONE_PIDFD | SIGCHLD | (shared_files ? CLONE_FILES : 0);
        long child = syscall(SYS_clone, flags, 0, (void *)4096, 0, 0);
        if (!child) _exit(90);
        CHECK(child == -1 && errno == EFAULT);
        CHECK(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
        CHECK(fcntl(candidate, F_GETFD) == -1 && errno == EBADF);
        int fd = -1;
        child = syscall(SYS_clone, flags, 0, &fd, 0, 0);
        if (!child) {
            int state = fcntl(candidate, F_GETFD);
            int ok = shared_files ? state == FD_CLOEXEC : state == -1 && errno == EBADF;
            _exit(ok ? 0 : 1);
        }
        CHECK(child > 0 && fd == candidate && fcntl(fd, F_GETFD) == FD_CLOEXEC);
        reap(child);
        CHECK(close(fd) == 0);
    }
}

/* Make a lost child-CPU update observable even on a tick-based scheduler. */
static void run_until_accounted(void) {
    for (int i = 0; i < 10000; ++i) {
        struct tms cpu;
        CHECK(times(&cpu) != (clock_t)-1);
        if (cpu.tms_utime || cpu.tms_stime) return;
        for (volatile int j = 0; j < 10000; ++j) {}
    }
    CHECK(0 && "no scheduler ticks");
}

/* WaterOS has a single 100 Hz scheduler counter and reports it once in utime. */
static clock_t usage_ticks(const struct rusage *usage) {
    CHECK(!usage->ru_stime.tv_sec && !usage->ru_stime.tv_usec);
    CHECK(usage->ru_utime.tv_usec % 10000 == 0);
    return usage->ru_utime.tv_sec * 100 + usage->ru_utime.tv_usec / 10000;
}

static clock_t waited_ticks(void) {
    struct tms cpu;
    struct rusage usage;
    CHECK(times(&cpu) != (clock_t)-1);
    CHECK(getrusage(RUSAGE_CHILDREN, &usage) == 0);
    CHECK(!cpu.tms_cstime && cpu.tms_cutime == usage_ticks(&usage));
    return cpu.tms_cutime;
}

static void check_nested_wait(void) {
    clock_t before = waited_ticks();
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        CHECK(waited_ticks() == 0);
        pid_t grandchild = fork();
        CHECK(grandchild >= 0);
        if (!grandchild) {
            run_until_accounted();
            _exit(0);
        }
        int status;
        struct rusage usage;
        CHECK(wait4(grandchild, &status, 0, &usage) == grandchild && status == 0);
        clock_t descendant = usage_ticks(&usage);
        CHECK(descendant > 0 && waited_ticks() == descendant);
        struct tms own;
        CHECK(times(&own) != (clock_t)-1);
        /* The process can gain ticks until it exits. This is a lower bound. */
        segment[1] = descendant + own.tms_utime;
        _exit(0);
    }
    siginfo_t info;
    struct rusage peek, observed, consumed;
    CHECK(syscall(SYS_waitid, P_PID, child, &info, WEXITED | WNOWAIT, &peek) == 0);
    CHECK(info.si_pid == child && info.si_status == 0 && segment[1] > 0);
    CHECK(usage_ticks(&peek) >= segment[1]);
    CHECK(syscall(SYS_waitid, P_PID, child, &info, WEXITED | WNOWAIT, &observed) == 0);
    CHECK(usage_ticks(&observed) == usage_ticks(&peek) && waited_ticks() == before);
    int status;
    CHECK(wait4(child, &status, 0, &consumed) == child && status == 0);
    CHECK(usage_ticks(&consumed) == usage_ticks(&peek));
    CHECK(waited_ticks() == before + usage_ticks(&consumed));
    CHECK(waitpid(child, NULL, WNOHANG) == -1 && errno == ECHILD);
    CHECK(waited_ticks() == before + usage_ticks(&consumed));
}

static void check_wait_faults(void) {
    void *fault = (void *)4096;
    for (int which = 0; which < 4; ++which) {
        struct tms before, after;
        CHECK(times(&before) != (clock_t)-1);
        pid_t child = fork();
        CHECK(child >= 0);
        if (!child) {
            if (!which) run_until_accounted();
            _exit(13);
        }
        siginfo_t info;
        CHECK(syscall(SYS_waitid, P_PID, child, fault, WEXITED | WNOWAIT, NULL) == -1
              && errno == EFAULT);
        struct rusage peek;
        CHECK(syscall(SYS_waitid, P_PID, child, &info, WEXITED | WNOWAIT, &peek) == 0);
        CHECK(info.si_pid == child && info.si_status == 13);
        CHECK(times(&after) != (clock_t)-1);
        CHECK(before.tms_cutime == after.tms_cutime && before.tms_cstime == after.tms_cstime);
        int status;
        long result;
        if (which < 2) {
            result = syscall(SYS_wait4, child, which ? &status : fault, 0, which ? fault : NULL);
        } else {
            result = syscall(SYS_waitid, P_PID, child, which == 2 ? fault : &info, WEXITED,
                             which == 2 ? NULL : fault);
        }
        CHECK(result == -1 && errno == EFAULT);
        CHECK(waitpid(child, NULL, WNOHANG) == -1 && errno == ECHILD);
        CHECK(times(&after) != (clock_t)-1);
        CHECK(after.tms_cutime == before.tms_cutime + usage_ticks(&peek));
        CHECK(after.tms_cstime == before.tms_cstime);
        if (!which) CHECK(usage_ticks(&peek) > 0);
    }
}

static void *worker(void *value) {
    CHECK(umask(0033) == 0022);
    return value;
}

static void check_threads(void) {
    umask(0022);
    for (int i = 0; i < 4; ++i) {
        pthread_t thread;
        void *value;
        CHECK(pthread_create(&thread, NULL, worker, &descriptor) == 0);
        CHECK(pthread_join(thread, &value) == 0 && value == &descriptor);
        CHECK(umask(0022) == 0033);
    }
}

static int adjust(void *arg) {
    struct sembuf operation = { .sem_num = 0, .sem_op = 1, .sem_flg = SEM_UNDO };
    CHECK(semop(*(int *)arg, &operation, 1) == 0);
    return 0;
}

static void check_undo(void) {
    int id = semget(IPC_PRIVATE, 1, IPC_CREAT | 0600);
    CHECK(id >= 0);
    reap(clone(adjust, stack + sizeof stack, SIGCHLD, &id));
    CHECK(semctl(id, 0, GETVAL) == 0);
    reap(clone(adjust, stack + sizeof stack, CLONE_SYSVSEM | SIGCHLD, &id));
    CHECK(semctl(id, 0, GETVAL) == 1);
    CHECK(unshare(CLONE_SYSVSEM) == 0);
    CHECK(semctl(id, 0, GETVAL) == 0);
    CHECK(semctl(id, 0, IPC_RMID) == 0);
}

int main(void) {
    int id = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600);
    CHECK(id >= 0);
    segment = shmat(id, NULL, 0);
    CHECK(segment != (void *)-1);
    *segment = 10;
    check_rollback();
    check_pidfd();
    check_wait_faults();
    check_nested_wait();
    check_undo();
    check_threads();
    check_shared(0);
    check_shared(1);
    CHECK(*segment == 12);
    visible = 7;
    int child = fork();
    CHECK(child >= 0);
    if (!child) {
        visible = 11;
        *segment = 17;
        CHECK(shmdt((const void *)segment) == 0);
        _exit(0);
    }
    reap(child);
    CHECK(visible == 7 && *segment == 17);
    struct shmid_ds info;
    CHECK(shmctl(id, IPC_STAT, &info) == 0 && info.shm_nattch == 1);
    CHECK(shmctl(id, IPC_RMID, NULL) == 0);
    CHECK(shmdt((const void *)segment) == 0);
    return 0;
}
