#define _GNU_SOURCE
#include "check.h"
#include <fcntl.h>
#include <sched.h>
#include <pthread.h>
#include <sys/sem.h>
#include <signal.h>
#include <stdint.h>
#include <string.h>
#include <sys/shm.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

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
