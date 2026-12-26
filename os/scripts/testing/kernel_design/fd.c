#define _GNU_SOURCE
#include "check.h"
#include <fcntl.h>
#include <stddef.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/uio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static void check_pair(int type) {
    int pair[2];
    CHECK(socketpair(AF_UNIX, type | SOCK_CLOEXEC, 0, pair) == 0);
    CHECK(fcntl(pair[0], F_GETFD) == FD_CLOEXEC && fcntl(pair[1], F_GETFD) == FD_CLOEXEC);
    int copy = dup(pair[0]);
    CHECK(copy >= 0 && fcntl(copy, F_GETFD) == 0);
    CHECK(fcntl(copy, F_SETFL, O_NONBLOCK) == 0);
    CHECK(fcntl(pair[0], F_GETFL) & O_NONBLOCK);
    CHECK(close(pair[0]) == 0);
    CHECK(send(copy, "x", 1, 0) == 1);
    char ch;
    CHECK(recv(pair[1], &ch, 1, 0) == 1 && ch == 'x');
    CHECK(close(copy) == 0 && close(pair[1]) == 0);
}

static void check_address(void) {
    struct sockaddr_un addr = { .sun_family = AF_UNIX, .sun_path = "\0wateros" };
    socklen_t len = offsetof(struct sockaddr_un, sun_path) + 8;
    int fd = socket(AF_UNIX, SOCK_STREAM, 0), other = socket(AF_UNIX, SOCK_STREAM, 0);
    CHECK(bind(fd, (struct sockaddr *)&addr, len) == 0);
    int alias = fcntl(fd, F_DUPFD_CLOEXEC, 32);
    CHECK(alias >= 32 && fcntl(alias, F_GETFD) == FD_CLOEXEC);
    CHECK(close(fd) == 0 && listen(alias, 1) == 0);
    CHECK(bind(other, (struct sockaddr *)&addr, len) == -1 && errno == EADDRINUSE);
    CHECK(syscall(SYS_close_range, alias, alias, 0) == 0);
    CHECK(bind(other, (struct sockaddr *)&addr, len) == 0);
    CHECK(close(other) == 0);
}

static void check_epoll(void) {
    int ep = epoll_create1(EPOLL_CLOEXEC);
    int p[2], q[2];
    CHECK(ep >= 0 && pipe(p) == 0);
    int alias = dup(p[0]);
    struct epoll_event event = { .events = EPOLLIN, .data.u64 = 100 };
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, p[0], &event) == 0);
    CHECK(close(p[0]) == 0 && pipe(q) == 0 && q[0] == p[0]);
    CHECK(epoll_ctl(ep, EPOLL_CTL_MOD, q[0], &event) == -1 && errno == ENOENT);
    event.data.u64 = 200;
    event.events |= EPOLLONESHOT;
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, q[0], &event) == 0);
    CHECK(write(p[1], "p", 1) == 1);
    struct epoll_event out;
    CHECK(epoll_wait(ep, &out, 1, 0) == 1 && out.data.u64 == 100);
    CHECK(close(alias) == 0 && epoll_wait(ep, &out, 1, 0) == 0);
    CHECK(write(q[1], "q", 1) == 1);
    CHECK(syscall(SYS_epoll_pwait, ep, (void *)4096, 1, 0, NULL, 8) == -1 && errno == EFAULT);
    CHECK(epoll_wait(ep, &out, 1, 0) == 1 && out.data.u64 == 200);
    CHECK(epoll_wait(ep, &out, 1, 0) == 0);
    int ep2 = epoll_create1(0), ep3 = dup(ep);
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, ep3, &event) == -1 && errno == EINVAL);
    CHECK(epoll_ctl(ep, EPOLL_CTL_ADD, ep2, &event) == 0);
    CHECK(epoll_ctl(ep2, EPOLL_CTL_ADD, ep, &event) == -1 && errno == ELOOP);
    CHECK(close(ep) == 0 && close(ep2) == 0);
    CHECK(epoll_ctl(ep3, EPOLL_CTL_MOD, q[0], &event) == 0);
    pid_t child = fork();
    CHECK(child != -1);
    if (child == 0) {
        CHECK(close(q[0]) == 0);
        CHECK(epoll_wait(ep3, &out, 1, 0) == 1 && out.data.u64 == 200);
        _exit(0);
    }
    int status;
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    CHECK(epoll_wait(ep3, &out, 1, 0) == 0);
    CHECK(close(ep3) == 0 && close(q[0]) == 0 && close(q[1]) == 0 && close(p[1]) == 0);
}

static void check_file_description(void) {
    int fd = open("/tmp/io-lease", O_CREAT | O_RDWR | O_TRUNC, 0600);
    CHECK(fd >= 0);
    int copy = dup(fd);
    CHECK(copy >= 0);
    struct iovec v[] = {{.iov_base = "ab", .iov_len = 2}, {.iov_base = "cd", .iov_len = 2}};
    CHECK(writev(fd, v, 2) == 4);
    CHECK(lseek(copy, 0, SEEK_CUR) == 4);
    CHECK(pwrite(copy, "X", 1, 1) == 1);
    CHECK(lseek(fd, 0, SEEK_CUR) == 4);
    CHECK(close(fd) == 0);
    int reuse = open("/tmp/io-other", O_CREAT | O_WRONLY | O_TRUNC, 0600);
    CHECK(reuse == fd);
    CHECK(write(reuse, "y", 1) == 1);
    CHECK(ftruncate(copy, 3) == 0);
    char data[4];
    CHECK(pread(copy, data, sizeof(data), 0) == 3 && memcmp(data, "aXc", 3) == 0);
    CHECK(lseek(reuse, 0, SEEK_END) == 1);
    CHECK(close(reuse) == 0 && close(copy) == 0);
    CHECK(unlink("/tmp/io-lease") == 0 && unlink("/tmp/io-other") == 0);
}

int main(int argc, char **argv) {
    if (argc == 2) {
        CHECK(fcntl(60, F_GETFD) == -1 && errno == EBADF);
        CHECK(fcntl(61, F_GETFD) == 0);
        return 0;
    }
    int first = eventfd(0, 0);
    CHECK(first >= 0 && close(first) == 0);
    CHECK(syscall(SYS_pipe2, (void *)4096, 0) == -1 && errno == EFAULT);
    CHECK(syscall(SYS_socketpair, AF_UNIX, SOCK_STREAM, 0, (void *)4096) == -1 && errno == EFAULT);
    int pair[2];
    CHECK(pipe2(pair, O_CLOEXEC) == 0 && pair[0] == first && pair[1] == first + 1);
    CHECK(fcntl(pair[1], F_GETFD) == FD_CLOEXEC);
    CHECK(close(pair[0]) == 0 && close(pair[1]) == 0);
    check_file_description();
    check_pair(SOCK_STREAM);
    check_pair(SOCK_DGRAM);
    check_address();
    check_epoll();
    int ep = epoll_create1(0);
    CHECK(dup3(ep, 60, O_CLOEXEC) == 60 && dup3(ep, 61, 0) == 61);
    execl(argv[0], argv[0], "after-exec", (char *)NULL);
    perror("exec");
    return 1;
}
