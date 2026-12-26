#define _GNU_SOURCE
#include "check.h"
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/select.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void check_edges(void) {
    int p[2];
    CHECK(pipe2(p, O_NONBLOCK) == 0);
    int ep = epoll_create1(0);
    CHECK(ep >= 0);
    struct epoll_event watch = {.events = EPOLLIN | EPOLLET, .data.u64 = 11}, out;
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, p[0], &watch) == 0);
    CHECK(write(p[1], "r", 1) == 1);
    struct pollfd outer = {.fd = ep, .events = POLLIN};
    CHECK(poll(&outer, 1, 0) == 1 && outer.revents == POLLIN);
    CHECK(epoll_wait(ep, &out, 1, 0) == 1 && out.data.u64 == 11);
    CHECK(poll(&outer, 1, 0) == 0 && outer.revents == 0);
    CHECK(epoll_wait(ep, &out, 1, 0) == 0);
    char buf[2];
    CHECK(read(p[0], buf, 1) == 1);
    /* No intermediate scan while empty. */
    CHECK(write(p[1], "ab", 2) == 2);
    CHECK(epoll_wait(ep, &out, 1, 0) == 1 && out.events == EPOLLIN);
    CHECK(epoll_ctl(ep, EPOLL_CTL_DEL, p[0], NULL) == 0);
    watch.events = EPOLLOUT | EPOLLET;
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, p[1], &watch) == 0);
    CHECK(epoll_wait(ep, &out, 1, 0) == 1 && out.events == EPOLLOUT);
    CHECK(epoll_wait(ep, &out, 1, 0) == 0);
    CHECK(read(p[0], buf, 2) == 2);
    int capacity = fcntl(p[1], F_GETPIPE_SZ);
    CHECK(capacity > 0);
    char *payload = calloc(1, capacity);
    CHECK(payload != NULL && write(p[1], payload, capacity) == capacity);
    CHECK(read(p[0], payload, capacity) == capacity);
    free(payload);
    CHECK(epoll_wait(ep, &out, 1, 0) == 1 && out.events == EPOLLOUT);
    CHECK(epoll_ctl(ep, EPOLL_CTL_DEL, p[1], NULL) == 0);
    watch.events = EPOLLIN | EPOLLET | EPOLLONESHOT;
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, p[0], &watch) == 0);
    CHECK(write(p[1], "x", 1) == 1);
    /* Failed copyout may not consume one-shot delivery. */
    CHECK(syscall(SYS_epoll_pwait, ep, (void *)4096, 1, 0, NULL, 8) == -1 && errno == EFAULT);
    CHECK(epoll_wait(ep, &out, 1, 0) == 1 && out.data.u64 == 11);
    CHECK(epoll_wait(ep, &out, 1, 0) == 0);
    watch.data.u64 = 12;
    CHECK(epoll_ctl(ep, EPOLL_CTL_MOD, p[0], &watch) == 0);
    CHECK(epoll_wait(ep, &out, 1, 0) == 1 && out.data.u64 == 12);
    CHECK(epoll_ctl(ep, EPOLL_CTL_DEL, p[0], NULL) == 0);
    CHECK(close(p[0]) == 0 && close(p[1]) == 0);
    int fd = eventfd(1, EFD_NONBLOCK);
    watch.events = EPOLLIN | EPOLLET;
    CHECK(fd >= 0 && epoll_ctl(ep, EPOLL_CTL_ADD, fd, &watch) == 0);
    CHECK(epoll_wait(ep, &out, 1, 0) == 1);
    uint64_t value;
    CHECK(read(fd, &value, sizeof(value)) == sizeof(value) && value == 1);
    CHECK(write(fd, &value, sizeof(value)) == sizeof(value));
    CHECK(epoll_wait(ep, &out, 1, 0) == 1);
    CHECK(close(fd) == 0 && close(ep) == 0);
}

static void check_waits(void) {
    int p[2], sv[2];
    CHECK(pipe(p) == 0 && socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
    struct pollfd fds[] = {{p[0], POLLIN, -1}, {sv[0], POLLIN, -1}, {-1, POLLIN, -1}};
    CHECK(poll(fds, 3, 0) == 0);
    CHECK(!fds[0].revents && !fds[1].revents && !fds[2].revents);
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        usleep(20000);
        _exit(write(sv[1], "x", 1) == 1 ? 0 : 1);
    }
    CHECK(poll(fds, 3, 2000) == 1 && (fds[1].revents & POLLIN));
    int status;
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && !WEXITSTATUS(status));
    fd_set readers, writers;
    FD_ZERO(&readers);
    FD_ZERO(&writers);
    FD_SET(sv[0], &readers);
    FD_SET(sv[0], &writers);
    struct timeval now = {0, 0};
    CHECK(select(sv[0] + 1, &readers, &writers, NULL, &now) == 2);
    CHECK(FD_ISSET(sv[0], &readers) && FD_ISSET(sv[0], &writers));
    int ep = epoll_create1(0);
    struct epoll_event watch = {.events = EPOLLIN | EPOLLET}, out;
    CHECK(ep >= 0 && epoll_ctl(ep, EPOLL_CTL_ADD, sv[0], &watch) == 0);
    CHECK(epoll_wait(ep, &out, 1, 0) == 1);
    char ch;
    CHECK(read(sv[0], &ch, 1) == 1 && ch == 'x');
    CHECK(write(sv[1], "y", 1) == 1);
    CHECK(epoll_wait(ep, &out, 1, 0) == 1 && (out.events & EPOLLIN));
    CHECK(close(ep) == 0);
    CHECK(close(p[0]) == 0 && close(p[1]) == 0);
    CHECK(close(sv[0]) == 0 && close(sv[1]) == 0);
    CHECK(poll(NULL, 0, 1) == 0);

    uint32_t word = 1;
    const int wait_private = 128;
    struct timespec ts = {0, 0};
    CHECK(syscall(SYS_futex, &word, wait_private, 0, &ts, NULL, 0) == -1 && errno == EAGAIN);
    CHECK(syscall(SYS_futex, &word, wait_private, 1, &ts, NULL, 0) == -1 && errno == ETIMEDOUT);
    ts.tv_nsec = 1000000;
    CHECK(syscall(SYS_futex, &word, wait_private, 1, &ts, NULL, 0) == -1 && errno == ETIMEDOUT);
    ts.tv_nsec = 1000000000;
    CHECK(syscall(SYS_futex, &word, wait_private, 1, &ts, NULL, 0) == -1 && errno == EINVAL);
}

struct replacement {
    int original, ready, ep;
};

static void *replace_and_arm(void *arg) {
    struct replacement *r = arg;
    usleep(20000);
    CHECK(dup2(r->ready, r->original) == r->original);
    usleep(20000);
    struct epoll_event event = {.events = EPOLLIN, .data.u64 = 90};
    CHECK(epoll_ctl(r->ep, EPOLL_CTL_ADD, r->original, &event) == 0);
    return NULL;
}

static void check_change_notifications(void) {
    int idle[2];
    CHECK(pipe(idle) == 0);
    /* A surviving alias prevents last-close/HUP from masking a missing slot notification. */
    int alias = dup(idle[0]);
    struct replacement r = {idle[0], eventfd(1, 0), epoll_create1(0)};
    CHECK(alias >= 0 && r.ready >= 0 && r.ep >= 0);
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, replace_and_arm, &r) == 0);
    struct pollfd set[] = {{alias, POLLIN, 0}, {r.original, POLLIN, 0}};
    CHECK(poll(set, 2, -1) == 1 && !set[0].revents && set[1].revents == POLLIN);
    struct epoll_event out;
    CHECK(epoll_wait(r.ep, &out, 1, -1) == 1 && out.data.u64 == 90);
    CHECK(pthread_join(thread, NULL) == 0);
    CHECK(close(alias) == 0 && close(r.original) == 0 && close(idle[1]) == 0);
    CHECK(close(r.ready) == 0 && close(r.ep) == 0);

    int timer = timerfd_create(CLOCK_MONOTONIC, 0);
    struct itimerspec spec = {.it_value = {.tv_nsec = 20000000}};
    CHECK(timer >= 0 && timerfd_settime(timer, 0, &spec, NULL) == 0);
    struct pollfd p = {timer, POLLIN, 0};
    CHECK(poll(&p, 1, -1) == 1 && p.revents == POLLIN);
    uint64_t count;
    CHECK(read(timer, &count, sizeof(count)) == sizeof(count) && count == 1);
    CHECK(poll(&p, 1, 1) == 0 && close(timer) == 0);
}

static volatile sig_atomic_t received;
static void on_signal(int signo) { received = signo; }

static void check_interrupt(void) {
    int ep = epoll_create1(0);
    CHECK(ep >= 0);
    struct epoll_event out;
    struct sigaction sa = {.sa_handler = on_signal};
    sigemptyset(&sa.sa_mask);
    CHECK(sigaction(SIGUSR1, &sa, NULL) == 0);
    sigset_t block, old, empty, after;
    sigemptyset(&block);
    sigemptyset(&empty);
    sigaddset(&block, SIGUSR1);
    CHECK(sigprocmask(SIG_BLOCK, &block, &old) == 0);
    CHECK(kill(getpid(), SIGUSR1) == 0 && !received);
    CHECK(epoll_pwait(ep, &out, 1, 500, &empty) == -1 && errno == EINTR);
    CHECK(received == SIGUSR1);
    CHECK(sigprocmask(SIG_SETMASK, &old, &after) == 0 && sigismember(&after, SIGUSR1) == 1);
    CHECK(close(ep) == 0);
}

// 普通信号合并时保留第一位发送者。读取出错后来源也必须随记录恢复。
static void check_pending_source(void) {
    sigset_t mask, saved;
    sigemptyset(&mask);
    sigaddset(&mask, SIGUSR2);
    CHECK(sigprocmask(SIG_BLOCK, &mask, &saved) == 0);
    int fd = signalfd(-1, &mask, SFD_NONBLOCK);
    CHECK(fd >= 0);
    pid_t parent = getpid();
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0)
        _exit(kill(parent, SIGUSR2) == 0 ? 0 : 1);
    int status;
    CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    CHECK(kill(parent, SIGUSR2) == 0);
    struct signalfd_siginfo info;
    CHECK(syscall(SYS_read, fd, 1UL, sizeof(info)) == -1 && errno == EFAULT);
    CHECK(read(fd, &info, sizeof(info)) == sizeof(info));
    CHECK(info.ssi_signo == SIGUSR2 && info.ssi_pid == (unsigned)child);
    CHECK(read(fd, &info, sizeof(info)) == -1 && errno == EAGAIN);
    CHECK(kill(parent, SIGUSR2) == 0);
    siginfo_t next;
    struct timespec zero = {0};
    CHECK(sigtimedwait(&mask, &next, &zero) == SIGUSR2 && next.si_pid == parent);
    CHECK(close(fd) == 0);
    CHECK(sigprocmask(SIG_SETMASK, &saved, NULL) == 0);
}

int main(void) {
    check_edges();
    check_waits();
    check_change_notifications();
    check_interrupt();
    check_pending_source();
    puts("ipc PASS");
    return 0;
}
