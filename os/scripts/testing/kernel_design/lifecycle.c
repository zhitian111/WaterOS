#define _GNU_SOURCE
#include "check.h"
#include <fcntl.h>
#include <sched.h>
#include <pthread.h>
#include <sys/msg.h>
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
#include <time.h>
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

static void pin_cpu(pid_t pid, uint64_t mask) {
    CHECK(syscall(SYS_sched_setaffinity, pid, sizeof mask, &mask) == 0);
    if (!pid) {
        unsigned cpu;
        CHECK(syscall(SYS_getcpu, &cpu, NULL, NULL) == 0);
        CHECK(cpu < 64 && (UINT64_C(1) << cpu) == mask);
    }
}

static void set_fifo(int priority) {
    struct sched_param param = { .sched_priority = priority };
    CHECK(syscall(SYS_sched_setscheduler, 0, SCHED_FIFO, &param) == 0);
}

/* On the driver's CPU, a FIFO child finishes switching out before its
 * SCHED_OTHER parent can resume. WNOWAIT leaves the event available. */
static pid_t leave_zombie(uint64_t cpu, int status) {
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        pin_cpu(0, cpu);
        set_fifo(1);
        _exit(status);
    }
    siginfo_t info = {0};
    CHECK(syscall(SYS_waitid, P_PID, child, &info, WEXITED | WNOWAIT, NULL) == 0);
    CHECK(info.si_pid == child && info.si_status == status);
    return child;
}

static void check_no_event(pid_t child) {
    siginfo_t info;
    memset(&info, 0x5a, sizeof(info));
    CHECK(syscall(SYS_waitid, P_PID, child, &info, WEXITED | WNOHANG, NULL) == 0);
    CHECK(info.si_pid == 0 && info.si_signo == 0);
    CHECK(syscall(SYS_waitid, P_PID, child, (void *)4096, WEXITED | WNOHANG, NULL) == -1
          && errno == EFAULT);
}

/* A blocked task saves its kernel stack on A, resumes on B while the outgoing
 * task must migrate to A, then immediately asks to leave B itself. Using A's
 * stale CPU id on resume would leave B's deferred migration slot occupied. */
static void check_migration(void) {
    uint64_t allowed = 0;
    CHECK(syscall(SYS_sched_getaffinity, 0, sizeof allowed, &allowed) > 0 && allowed);
    uint64_t a = allowed & -allowed;
    uint64_t other = allowed & ~a;
    if (!other) {
        puts("[lifecycle] migration skipped (one available CPU)");
        return;
    }
    uint64_t b = other & -other;

    /* Keep FIFO policy and affinity changes local to these two processes. */
    pid_t driver = fork();
    CHECK(driver >= 0);
    if (driver) {
        reap(driver);
        puts("[lifecycle] cross-CPU switch passed");
        return;
    }
    pin_cpu(0, a);
    int ready[2], resume[2];
    CHECK(pipe(ready) == 0 && pipe(resume) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    char byte;
    if (!child) {
        close(ready[0]);
        close(resume[1]);
        pin_cpu(0, a);
        /* Outrank the driver on A until we block in read. */
        set_fifo(1);
        CHECK(write(ready[1], "r", 1) == 1);
        CHECK(read(resume[0], &byte, 1) == 1 && byte == 'g');
        unsigned cpu;
        CHECK(syscall(SYS_getcpu, &cpu, NULL, NULL) == 0);
        CHECK(cpu < 64 && (UINT64_C(1) << cpu) == b);
        pin_cpu(0, a);
        _exit(0);
    }
    close(ready[1]);
    close(resume[0]);
    CHECK(read(ready[0], &byte, 1) == 1 && byte == 'r');
    check_no_event(child);
    pid_t later = leave_zombie(a, 27);
    pid_t last = leave_zombie(a, 28);
    CHECK(child < later && later < last);
    /* Queue the child on B without preempting the driver until it leaves B. */
    set_fifo(2);
    pin_cpu(0, b);
    pin_cpu(child, b);
    CHECK(write(resume[1], "g", 1) == 1);
    pin_cpu(0, a);
    /* On A, the higher-priority driver wakes as soon as the PCB publishes
     * exit. WNOWAIT can observe it. The TCB is still live, so WNOHANG must
     * not spin or consume it. Blocking wait must let the child finish. */
    siginfo_t info = {0};
    CHECK(syscall(SYS_waitid, P_PID, child, &info, WEXITED | WNOWAIT, NULL) == 0);
    CHECK(info.si_pid == child && info.si_status == 0);
    CHECK(waitpid(child, NULL, WNOHANG) == 0);
    check_no_event(child);
    /* The first matching PCB is pending. Both later children are already
     * reapable, including when selecting by the driver's process group. */
    CHECK(syscall(SYS_waitid, P_ALL, 0, &info, WEXITED | WNOWAIT, NULL) == 0);
    CHECK(info.si_pid == child && info.si_status == 0);
    int status;
    CHECK(waitpid(-1, &status, WNOHANG) == later);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 27);
    CHECK(syscall(SYS_waitid, P_PGID, 0, &info, WEXITED | WNOHANG, NULL) == 0);
    CHECK(info.si_pid == last && info.si_status == 28);
    CHECK(waitpid(-1, NULL, WNOHANG) == 0);
    reap(child);
    _exit(0);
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

/* Keep both tasks on one CPU. The FIFO peer runs until its next blocking
 * call, so removing the queue really does wake an existing receiver. */
static void check_sysv_messages(void) {
    pid_t driver = fork();
    CHECK(driver >= 0);
    if (driver) {
        reap(driver);
        return;
    }
    uint64_t allowed = 0;
    CHECK(syscall(SYS_sched_getaffinity, 0, sizeof allowed, &allowed) > 0 && allowed);
    uint64_t cpu = allowed & -allowed;
    pin_cpu(0, cpu);
    int id = msgget(IPC_PRIVATE, IPC_CREAT | 0600);
    CHECK(id >= 0);
    struct msqid_ds ds;
    CHECK(msgctl(id, IPC_STAT, &ds) == 0);
    ds.msg_qbytes = 1;
    CHECK(msgctl(id, IPC_SET, &ds) == 0);
    struct { long type; char byte; } msg = { 1, 'a' };
    CHECK(msgrcv(id, &msg, 1, 0, IPC_NOWAIT) == -1 && errno == ENOMSG);
    int ready[2];
    CHECK(pipe(ready) == 0);
    pid_t peer = fork();
    CHECK(peer >= 0);
    if (!peer) {
        pin_cpu(0, cpu);
        set_fifo(1);
        CHECK(msgsnd(id, &msg, 1, 0) == 0);
        CHECK(write(ready[1], "r", 1) == 1);
        msg.type = 2;
        CHECK(msgsnd(id, &msg, 1, 0) == 0); /* IPC_SET expands capacity. */
        msg.type = 3;
        CHECK(msgsnd(id, &msg, 1, 0) == 0); /* A receive frees space. */
        CHECK(msgrcv(id, &msg, 1, 4, 0) == 1 && msg.byte == 'b');
        msg.type = 5;
        CHECK(msgsnd(id, &msg, 1, 0) == 0);
        CHECK(msgrcv(id, &msg, 1, 6, 0) == -1 && errno == EIDRM);
        _exit(0);
    }
    char byte;
    CHECK(read(ready[0], &byte, 1) == 1);
    CHECK(msgsnd(id, &msg, 1, IPC_NOWAIT) == -1 && errno == EAGAIN);
    ds.msg_qbytes = 2;
    CHECK(msgctl(id, IPC_SET, &ds) == 0);
    CHECK(msgrcv(id, &msg, 1, 2, 0) == 1 && msg.type == 2);
    CHECK(msgrcv(id, &msg, 1, 3, 0) == 1 && msg.type == 3);
    CHECK(syscall(SYS_msgrcv, id, (void *)4096, 1, 1, 0) == -1 && errno == EFAULT);
    CHECK(msgrcv(id, &msg, 1, 1, IPC_NOWAIT) == 1 && msg.type == 1 && msg.byte == 'a');
    msg.type = 4;
    msg.byte = 'b';
    CHECK(msgsnd(id, &msg, 1, 0) == 0);
    CHECK(msgrcv(id, &msg, 1, 5, 0) == 1 && msg.byte == 'b');
    CHECK(msgctl(id, IPC_RMID, NULL) == 0);
    reap(peer);
    _exit(0);
}

static void await_sem_waiter(int id, int number, int command) {
    for (int i = 0; i < 100; ++i) {
        int count = semctl(id, number, command);
        if (count == 1) return;
        CHECK(count == 0);
        usleep(1000);
    }
    CHECK(0 && "semaphore waiter never registered");
}

static void interrupt_semop(int signo) { (void)signo; }

static void check_sysv_semaphores(void) {
    int id = semget(IPC_PRIVATE, 2, IPC_CREAT | 0600);
    CHECK(id >= 0);
    struct sembuf both[] = {{0, -1, 0}, {1, -1, 0}};
    struct timespec timeout = { .tv_nsec = 20000000 };
    CHECK(semtimedop(id, both, 2, &timeout) == -1 && errno == EAGAIN);
    CHECK(semctl(id, 0, GETNCNT) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        CHECK(semop(id, both, 2) == 0);
        _exit(0);
    }
    await_sem_waiter(id, 0, GETNCNT);
    CHECK(syscall(SYS_semctl, id, 0, SETVAL, 1) == 0);
    await_sem_waiter(id, 1, GETNCNT);
    CHECK(semctl(id, 0, GETNCNT) == 0 && semctl(id, 0, GETVAL) == 1);
    unsigned short values[] = {1, 1};
    CHECK(syscall(SYS_semctl, id, 0, SETALL, values) == 0);
    reap(child);
    CHECK(semctl(id, 0, GETVAL) == 0 && semctl(id, 1, GETVAL) == 0);
    CHECK(semctl(id, 1, GETNCNT) == 0);

    child = fork();
    CHECK(child >= 0);
    if (!child) {
        struct sigaction sa = { .sa_handler = interrupt_semop };
        CHECK(sigemptyset(&sa.sa_mask) == 0 && sigaction(SIGUSR1, &sa, NULL) == 0);
        CHECK(semop(id, both, 2) == -1 && errno == EINTR);
        CHECK(semctl(id, 0, GETNCNT) == 0);
        CHECK(semop(id, &both[1], 1) == -1 && errno == EIDRM);
        _exit(0);
    }
    await_sem_waiter(id, 0, GETNCNT);
    CHECK(kill(child, SIGUSR1) == 0);
    await_sem_waiter(id, 1, GETNCNT);
    CHECK(semctl(id, 0, IPC_RMID) == 0);
    reap(child);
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
    pid_t child = fork();
    CHECK(child >= 0);
    if (!child) {
        struct sembuf zero = { .sem_num = 0, .sem_op = 0 };
        CHECK(semop(id, &zero, 1) == 0);
        _exit(0);
    }
    await_sem_waiter(id, 0, GETZCNT);
    CHECK(unshare(CLONE_SYSVSEM) == 0);
    reap(child);
    CHECK(semctl(id, 0, GETZCNT) == 0);
    CHECK(semctl(id, 0, GETVAL) == 0);
    CHECK(semctl(id, 0, IPC_RMID) == 0);
}

/* Both wait APIs may select the same zombie. Only one waiter may consume it. */
struct race_waiter {
    int notify;
    pid_t child;
    int waitid;
    int consumed;
};

static void *race_wait(void *arg) {
    struct race_waiter *waiter = arg;
    CHECK(write(waiter->notify, "w", 1) == 1);
    if (waiter->waitid) {
        siginfo_t info = {0};
        if (waitid(P_PID, waiter->child, &info, WEXITED) == 0) {
            CHECK(info.si_pid == waiter->child && info.si_status == 14);
            waiter->consumed = 1;
            return NULL;
        }
    } else {
        int status = 0;
        if (waitpid(waiter->child, &status, 0) == waiter->child) {
            CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 14);
            waiter->consumed = 1;
            return NULL;
        }
    }
    CHECK(errno == ECHILD);
    return NULL;
}

static void check_concurrent_wait(void) {
    int ready[2], release[2];
    CHECK(pipe(ready) == 0 && pipe(release) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    char byte;
    if (!child) {
        close(release[1]);
        CHECK(read(release[0], &byte, 1) == 1);
        _exit(14);
    }
    close(release[0]);
    pthread_t threads[2];
    struct race_waiter waiters[2] = {{ ready[1], child, 0, 0 }, { ready[1], child, 1, 0 }};
    for (int i = 0; i < 2; ++i)
        CHECK(pthread_create(&threads[i], NULL, race_wait, &waiters[i]) == 0);
    for (int i = 0; i < 2; ++i)
        CHECK(read(ready[0], &byte, 1) == 1);
    CHECK(write(release[1], "g", 1) == 1);
    for (int i = 0; i < 2; ++i)
        CHECK(pthread_join(threads[i], NULL) == 0);
    CHECK(waiters[0].consumed + waiters[1].consumed == 1);
    close(release[1]);
    close(ready[0]);
    close(ready[1]);
}

/* Both waiters see one already published STOP or CONT. The loser must
 * finish without consuming the next change or waiting for a second one. */
struct job_waiter {
    pthread_barrier_t *gate;
    pid_t child;
    int signal;
    int waitid;
    int consumed;
};

static void check_job_info(const siginfo_t *info, pid_t child, int sig) {
    CHECK(info->si_pid == child && info->si_signo == SIGCHLD);
    CHECK(info->si_code == (sig == SIGSTOP ? CLD_STOPPED : CLD_CONTINUED));
    CHECK(info->si_status == sig);
}

static void *race_job_event(void *arg) {
    struct job_waiter *w = arg;
    int options = WNOHANG | (w->signal == SIGSTOP ? WUNTRACED : WCONTINUED);
    int rc = pthread_barrier_wait(w->gate);
    CHECK(rc == 0 || rc == PTHREAD_BARRIER_SERIAL_THREAD);
    if (w->waitid) {
        siginfo_t info;
        memset(&info, 0x5a, sizeof(info));
        CHECK(syscall(SYS_waitid, P_PID, w->child, &info, options, NULL) == 0);
        if (!info.si_pid) {
            CHECK(!info.si_signo);
            return NULL;
        }
        check_job_info(&info, w->child, w->signal);
    } else {
        int status = 0;
        long pid = syscall(SYS_wait4, w->child, &status, options, NULL);
        if (!pid) return NULL;
        CHECK(pid == w->child);
        if (w->signal == SIGSTOP) CHECK(WIFSTOPPED(status) && WSTOPSIG(status) == SIGSTOP);
        else CHECK(WIFCONTINUED(status));
    }
    w->consumed = 1;
    return NULL;
}

static void check_job_event(pid_t child, int sig) {
    int options = WNOHANG | (sig == SIGSTOP ? WSTOPPED : WCONTINUED);
    CHECK(kill(child, sig) == 0);
    siginfo_t info;
    int status;
    void *fault = (void *)4096;
    /* Fail each ABI's primary write and the rusage write after a valid
     * primary write. A failed peek must also leave the event available. */
    CHECK(syscall(SYS_waitid, P_PID, child, fault, options | WNOWAIT, NULL) == -1
          && errno == EFAULT);
    CHECK(syscall(SYS_wait4, child, fault, options, NULL) == -1 && errno == EFAULT);
    CHECK(syscall(SYS_wait4, child, &status, options, fault) == -1 && errno == EFAULT);
    CHECK(syscall(SYS_waitid, P_PID, child, fault, options, NULL) == -1 && errno == EFAULT);
    CHECK(syscall(SYS_waitid, P_PID, child, &info, options, fault) == -1 && errno == EFAULT);
    for (int i = 0; i < 2; ++i) {
        CHECK(syscall(SYS_waitid, P_PID, child, &info, options | WNOWAIT, NULL) == 0);
        check_job_info(&info, child, sig);
    }

    pthread_barrier_t gate;
    CHECK(pthread_barrier_init(&gate, NULL, 2) == 0);
    pthread_t threads[2];
    struct job_waiter waiters[2] = {{ &gate, child, sig, 0, 0 }, { &gate, child, sig, 1, 0 }};
    for (int i = 0; i < 2; ++i)
        CHECK(pthread_create(&threads[i], NULL, race_job_event, &waiters[i]) == 0);
    for (int i = 0; i < 2; ++i)
        CHECK(pthread_join(threads[i], NULL) == 0);
    CHECK(pthread_barrier_destroy(&gate) == 0);
    CHECK(waiters[0].consumed + waiters[1].consumed == 1);
    CHECK(syscall(SYS_wait4, child, NULL, options, NULL) == 0);
    CHECK(syscall(SYS_waitid, P_PID, child, &info, options | WNOWAIT, NULL) == 0);
    CHECK(!info.si_pid && !info.si_signo);
}

static void check_job_control(void) {
    int ready[2], release[2];
    CHECK(pipe(ready) == 0 && pipe(release) == 0);
    pid_t child = fork();
    CHECK(child >= 0);
    char byte;
    if (!child) {
        close(ready[0]);
        close(release[1]);
        CHECK(write(ready[1], "r", 1) == 1);
        CHECK(read(release[0], &byte, 1) == 1);
        _exit(0);
    }
    close(ready[1]);
    close(release[0]);
    CHECK(read(ready[0], &byte, 1) == 1);
    for (int round = 0; round < 2; ++round) {
        check_job_event(child, SIGSTOP);
        check_job_event(child, SIGCONT);
    }
    CHECK(write(release[1], "g", 1) == 1);
    reap(child);
    close(release[1]);
    close(ready[0]);
}

int main(void) {
    check_migration();
    check_concurrent_wait();
    check_job_control();
    int id = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600);
    CHECK(id >= 0);
    {
        struct shmid_ds info;
        CHECK(shmat(id, (void *)1, 0) == (void *)-1 && errno == EINVAL);
        CHECK(shmctl(id, IPC_STAT, &info) == 0 && info.shm_nattch == 0);
    }
    segment = shmat(id, NULL, 0);
    CHECK(segment != (void *)-1);
    *segment = 10;
    check_rollback();
    check_pidfd();
    check_wait_faults();
    check_nested_wait();
    check_sysv_messages();
    check_sysv_semaphores();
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
