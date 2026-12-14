// SPDX-License-Identifier: GPL-2.0-only
#define _GNU_SOURCE
#include <sys/file.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/signalfd.h>
#include <sys/wait.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <time.h>
#include <unistd.h>
#ifndef LOG_DIR
#define LOG_DIR "/run/p2l/logs"
#endif
#define LOG_LIMIT (64 * 1024)

static pid_t child;
static void close_fd(int fd) { if (close(fd) < 0) perror("p2l-log-run close"); }
static void fail(const char *context) {
    int error = errno;
    fprintf(stderr, "p2l-log-run: %s: %s\n", context, strerror(error));
    if (child > 0) {
        if (kill(-child, SIGKILL) < 0 && errno != ESRCH) perror("p2l-log-run fatal kill");
        while (waitpid(child, NULL, 0) < 0) { if (errno != EINTR) { perror("p2l-log-run fatal wait"); break; } }
    }
    exit(1);
}
static void write_all(int fd, const char *data, size_t length) {
    while (length) {
        ssize_t n = write(fd, data, length);
        if (n < 0) { if (errno == EINTR) continue; fail("write service log"); }
        if (!n) { errno = EIO; fail("empty write service log"); }
        data += n; length -= (size_t)n;
    }
}
static long long now_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0) fail("clock_gettime");
    return (long long)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}
static bool known_tag(const char *tag) {
    static const char *tags[] = {"dbus", "bluetooth", "wifi", "ssh", "web", "adb", "usb-console", "radio"};
    for (size_t i = 0; i < sizeof(tags)/sizeof(tags[0]); i++) if (!strcmp(tag, tags[i])) return true;
    return false;
}
int main(int argc, char **argv) {
    if (argc < 3 || !known_tag(argv[1]) || argv[2][0] != '/') {
        fprintf(stderr, "usage: p2l-log-run <fixed-service-tag> /absolute/executable [args...]\n"); return 2;
    }
    if (mkdir(LOG_DIR, 0700) < 0 && errno != EEXIST) fail("create log directory");
    char path[256], old[256], lock_path[256];
    snprintf(path, sizeof(path), LOG_DIR "/%s.log", argv[1]);
    snprintf(old, sizeof(old), LOG_DIR "/%s.log.1", argv[1]);
    snprintf(lock_path, sizeof(lock_path), LOG_DIR "/%s.lock", argv[1]);
    int lock = open(lock_path, O_CREAT | O_WRONLY | O_CLOEXEC, 0600);
    if (lock < 0 || flock(lock, LOCK_EX | LOCK_NB) < 0) fail("lock one service log owner");
    int log = open(path, O_CREAT | O_APPEND | O_WRONLY | O_CLOEXEC, 0600);
    struct stat st;
    if (log < 0 || fstat(log, &st) < 0) fail("open service log");
    size_t used = (size_t)st.st_size;
    int pipefd[2];
    if (pipe2(pipefd, O_CLOEXEC) < 0) fail("create output pipe");
    sigset_t mask, original_mask;
    sigemptyset(&mask);
    sigaddset(&mask,SIGTERM); sigaddset(&mask,SIGINT); sigaddset(&mask,SIGHUP); sigaddset(&mask,SIGCHLD);
    if (sigprocmask(SIG_BLOCK,&mask,&original_mask) < 0) fail("block owned-service signals");
    int signals = signalfd(-1,&mask,SFD_CLOEXEC | SFD_NONBLOCK);
    if (signals < 0) fail("create service signal descriptor");
    pid_t owner = getpid();
    child = fork();
    if (child < 0) { child = 0; fail("fork service"); }
    if (!child) {
        if (sigprocmask(SIG_SETMASK,&original_mask,NULL) < 0) { perror("p2l-log-run child signal mask"); _exit(126); }
        if (prctl(PR_SET_PDEATHSIG, SIGKILL) < 0 || getppid() != owner || setpgid(0, 0) < 0) {
            perror("p2l-log-run establish child ownership"); _exit(126);
        }
        close_fd(pipefd[0]);
        if (dup2(pipefd[1], STDOUT_FILENO) < 0 || dup2(pipefd[1], STDERR_FILENO) < 0) {
            perror("p2l-log-run child stdio"); _exit(126);
        }
        execv(argv[2], argv + 2);
        perror("p2l-log-run exec service"); _exit(127);
    }
    if (setpgid(child, child) < 0 && !(errno == EACCES && getpgid(child) == child)) fail("own service process group");
    close_fd(pipefd[1]);
    if (fcntl(pipefd[0], F_SETFL, O_NONBLOCK) < 0) fail("nonblocking service output");
    long long deadline = 0;
    bool exited = false, eof = false;
    long long drain_until = 0;
    int status = 0;
    for (;;) {
        struct signalfd_siginfo info;
        for (;;) {
            ssize_t n = read(signals,&info,sizeof(info));
            if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) break;
            if (n < 0 && errno == EINTR) continue;
            if (n != (ssize_t)sizeof(info)) fail("read service signal descriptor");
            if (info.ssi_signo != SIGCHLD && !exited) {
                if (kill(-child,(int)info.ssi_signo) < 0 && errno != ESRCH) fail("forward service signal");
                if (!deadline) deadline = now_ms() + 5000;
            }
        }
        char buffer[4096];
        // Bound each drain so output cannot starve signal handling/reaping.
        for (int i = 0; i < 8; i++) {
            ssize_t n = read(pipefd[0], buffer, sizeof(buffer));
            if (n > 0) {
                if (used + (size_t)n > LOG_LIMIT) {
                    close_fd(log);
                    if (rename(path, old) < 0) fail("rotate service log");
                    log = open(path, O_CREAT | O_TRUNC | O_WRONLY | O_CLOEXEC, 0600);
                    if (log < 0) fail("open rotated service log");
                    used = 0;
                }
                write_all(log, buffer, (size_t)n); used += (size_t)n;
            } else if (!n) { eof = true; break; }
            else if (errno == EAGAIN || errno == EWOULDBLOCK) break;
            else if (errno != EINTR) fail("read service output");
        }
        if (exited) {
            if (eof) break;
            if (now_ms() >= drain_until) {
                fprintf(stderr,"p2l-log-run: service exited but descendants kept output open; final drain timed out\n");
                break;
            }
        } else {
            pid_t reaped = waitpid(child, &status, WNOHANG);
            if (reaped < 0 && errno != EINTR) fail("wait service");
            if (reaped == child) {
                exited = true; drain_until = now_ms() + 1000;
                if (kill(-child, SIGKILL) < 0 && errno != ESRCH) fail("remove service descendants");
                continue; // Drain to EOF, bounded against detached descendants retaining the pipe.
            }
            if (deadline && now_ms() >= deadline) {
                if (kill(-child, SIGKILL) < 0 && errno != ESRCH) fail("kill service after stop timeout");
                deadline = now_ms() + 5000;
            }
        }
        int timeout = -1;
        if (exited || deadline) {
            long long remaining = (exited ? drain_until : deadline) - now_ms();
            timeout = remaining > 0 ? (int)remaining : 0;
        }
        struct pollfd fds[2] = {{.fd = eof ? -1 : pipefd[0], .events = POLLIN}, {.fd = signals, .events = POLLIN}};
        if (poll(fds, 2, timeout) < 0 && errno != EINTR) fail("poll service output and signals");
    }
    child = 0;
    close_fd(pipefd[0]); close_fd(signals); close_fd(log); close_fd(lock);
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}
