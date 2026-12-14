// SPDX-License-Identifier: GPL-2.0-only
#define _GNU_SOURCE
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/stat.h>
#include <sys/file.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <poll.h>
#include <signal.h>
#include <time.h>
#include <stddef.h>
#include <fcntl.h>
#include <unistd.h>
#include <errno.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifndef APP_EXEC
#define APP_EXEC "/usr/bin/catplay_c2a"
#endif
#ifndef STATE_DIR
#define STATE_DIR "/run/p2l"
#endif
#ifndef BUSINESS_MARKER
#define BUSINESS_MARKER "/etc/p2l/business"
#endif
#ifndef DIAGNOSTIC_DIR
#define DIAGNOSTIC_DIR "/persist/diagnostics"
#endif
#define PERSIST_READY STATE_DIR "/persist-ready"
#define NETWORK_READY STATE_DIR "/network-ready"
#define CONTROL STATE_DIR "/app-control.sock"
#ifndef USB_CONTROL
#define USB_CONTROL STATE_DIR "/usb-manager.sock"
#endif
#define LOG_PATH STATE_DIR "/app.log"
#define OLD_LOG STATE_DIR "/app.log.1"
#define LOG_LIMIT (64 * 1024)
#define STOP_MS 5000
#define RETRY_MS 2000

static pid_t child;
static int log_fd = -1, output_fd = -1;
static size_t log_size;
static bool desired, stopping, usb_pending = true, usb_waiting, business;
static long long usb_retry_at, usb_deadline;
static int last_exit = -1;
static long long stop_at, retry_at, drain_until;
static unsigned long long generation, crash_count;
static long long started_ms, exited_ms;
static volatile sig_atomic_t quitting;

static long long now_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0) { perror("p2l-app clock_gettime"); exit(1); }
    return (long long)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}
static void fail(const char *operation) {
    int error = errno;
    fprintf(stderr, "p2l-app: %s: %s\n", operation, strerror(error));
    if (child > 0) {
        fprintf(stderr, "p2l-app: fatal supervisor error; killing owned process group %d\n", child);
        if (kill(-child, SIGKILL) < 0 && errno != ESRCH) perror("p2l-app fatal kill");
        while (waitpid(child, NULL, 0) < 0) { if (errno != EINTR) { perror("p2l-app fatal waitpid"); break; } }
    }
    exit(1);
}
static void close_fd(int fd) { if (close(fd) < 0) perror("p2l-app close fd"); }
static void write_bytes(int fd, const char *data, size_t length) {
    while (length) {
        ssize_t count = write(fd, data, length);
        if (count < 0) { if (errno == EINTR) continue; fail("write log/output"); }
        if (!count) { errno = EIO; fail("zero write log/output"); }
        data += count; length -= (size_t)count;
    }
}
static void append_log(const char *data, size_t length) {
    if (log_size + length > LOG_LIMIT) {
        close_fd(log_fd);
        if (rename(LOG_PATH, OLD_LOG) < 0) fail("rotate app log");
        log_fd = open(LOG_PATH, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
        if (log_fd < 0) fail("open rotated app log");
        log_size = 0;
    }
    write_bytes(log_fd, data, length);
    log_size += length;
}
static void event(const char *text) {
    fprintf(stderr, "p2l-app: %s\n", text);
    append_log("[supervisor] ", 13); append_log(text, strlen(text)); append_log("\n", 1);
}
static void stop_child(void) {
    if (!child || stopping) return;
    event("sending SIGTERM to application process group; waiting up to 5 seconds");
    if (kill(-child, SIGTERM) < 0 && errno != ESRCH) fail("SIGTERM application");
    stopping = true; stop_at = now_ms() + STOP_MS;
}
static void start_child(void) {
    int pipefd[2];
    if (pipe2(pipefd, O_CLOEXEC) < 0) fail("pipe application output");
    pid_t owner = getpid();
    child = fork();
    if (child < 0) { child = 0; fail("fork application"); }
    if (!child) {
        close_fd(pipefd[0]);
        if (prctl(PR_SET_PDEATHSIG, SIGKILL) < 0 || getppid() != owner) {
            fprintf(stderr, "p2l-app: cannot retain supervisor ownership; child exiting\n"); _exit(126);
        }
        if (setpgid(0, 0) < 0) { perror("p2l-app child setpgid"); _exit(126); }
        int input = open("/dev/null", O_RDONLY | O_CLOEXEC);
        if (input < 0 || dup2(input, STDIN_FILENO) < 0 || dup2(pipefd[1], STDOUT_FILENO) < 0 || dup2(pipefd[1], STDERR_FILENO) < 0) {
            perror("p2l-app child stdio"); _exit(126);
        }
        if (chdir("/") < 0) { perror("p2l-app child chdir"); _exit(126); }
        execl(APP_EXEC, APP_EXEC, (char *)NULL);
        perror("p2l-app exec " APP_EXEC); _exit(127);
    }
    if (setpgid(child, child) < 0 && !(errno == EACCES && getpgid(child) == child)) fail("set application process group");
    close_fd(pipefd[1]); output_fd = pipefd[0];
    if (fcntl(output_fd, F_SETFL, O_NONBLOCK) < 0) fail("nonblocking application output");
    generation++; started_ms = now_ms();
    event("application started");
}
static void drain_output(void) {
    char bytes[4096];
    // Bound each drain so a noisy application cannot starve control requests.
    for (int i = 0; i < 8 && output_fd >= 0; ++i) {
        ssize_t length = read(output_fd, bytes, sizeof(bytes));
        if (length > 0) append_log(bytes, (size_t)length);
        else if (!length) { close_fd(output_fd); output_fd = -1; }
        else if (errno == EAGAIN || errno == EWOULDBLOCK) break;
        else if (errno != EINTR) fail("read application output");
    }
}
static void status_json(char *buffer, size_t size, bool ok, int error) {
    const bool waiting_network = business && access(NETWORK_READY, F_OK) < 0;
    const char *state = child ? (stopping ? "stopping" : "running") : (desired ? (waiting_network ? "waiting_network" : "waiting") : "stopped");
    snprintf(buffer, size, "{\"ok\":%s,\"desired_running\":%s,\"state\":\"%s\",\"pid\":%d,\"last_exit\":%d,\"errno\":%d,\"usb_reset_pending\":%s,\"generation\":%llu,\"started_monotonic_ms\":%lld,\"exited_monotonic_ms\":%lld,\"restart_count\":%llu,\"crash_count\":%llu}\n",
             ok ? "true" : "false", desired ? "true" : "false", state, child, last_exit, error, usb_pending ? "true" : "false", generation, started_ms, exited_ms, generation ? generation - 1 : 0, crash_count);
}
static int can_start(void) {
    if (business && access(PERSIST_READY, F_OK) < 0) {
        int error = errno;
        fprintf(stderr, "p2l-app: persistent state not ready (%s): %s; refusing application start\n", PERSIST_READY, strerror(error));
        return error;
    }
    if (access(APP_EXEC, X_OK) < 0) {
        int error = errno;
        fprintf(stderr, "p2l-app: cannot start %s: %s\n", APP_EXEC, strerror(error));
        return error;
    }
    return 0;
}
static void command(int server) {
    int fd = accept4(server, NULL, NULL, SOCK_CLOEXEC | SOCK_NONBLOCK);
    if (fd < 0) { if (errno == EINTR || errno == EAGAIN) return; fail("accept app control"); }
    struct pollfd p = { .fd = fd, .events = POLLIN };
    int result = poll(&p, 1, 100);
    char request[32] = {0}, response[512];
    int error = 0;
    ssize_t count = -1;
    if (result < 0) perror("p2l-app poll control request");
    if (result > 0) {
        count = recv(fd, request, sizeof(request), MSG_TRUNC);
        if (count < 0) perror("p2l-app receive control request");
    }
    if (count <= 0 || count >= (ssize_t)sizeof(request)) error = EINVAL;
    else if (!strcmp(request, "status")) { /* Status is always owned by this supervisor. */ }
    else if (!strcmp(request, "stop")) { desired = false; stop_child(); }
    else if (!strcmp(request, "start") || !strcmp(request, "restart")) {
        error = can_start();
        if (!error) { desired = true; retry_at = 0; if (!child) { usb_pending = true; usb_retry_at = 0; } if (!strcmp(request, "restart")) stop_child(); }
    } else error = EINVAL;
    if (error) fprintf(stderr, "p2l-app: rejected control request: %s\n", strerror(error));
    status_json(response, sizeof(response), !error, error);
    if (send(fd, response, strlen(response), MSG_NOSIGNAL) < 0) perror("p2l-app send control response");
    close_fd(fd);
}
static int usb_client_socket(void) {
    static unsigned sequence;
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (fd < 0) fail("create app USB reset socket");
    // A new abstract return address per attempt rejects replies to timed-out requests.
    struct sockaddr_un address = { .sun_family = AF_UNIX };
    int size = snprintf(address.sun_path + 1, sizeof(address.sun_path) - 1, "p2l-app-usb.%ld.%u", (long)getpid(), ++sequence);
    if (bind(fd, (struct sockaddr *)&address, offsetof(struct sockaddr_un, sun_path) + 1 + (size_t)size) < 0) fail("bind app USB reset reply address");
    return fd;
}
static int maintain_usb(int fd) {
    if (!usb_pending) return fd;
    if (usb_waiting && now_ms() >= usb_deadline) {
        event("USB baseline reset reply timed out; retrying transaction");
        close_fd(fd); fd = usb_client_socket();
        usb_waiting = false; usb_retry_at = now_ms() + RETRY_MS;
    }
    if (!usb_waiting && now_ms() >= usb_retry_at) {
        struct sockaddr_un address = { .sun_family = AF_UNIX };
        strcpy(address.sun_path, USB_CONTROL);
        if (sendto(fd, "restore", 7, MSG_NOSIGNAL, (struct sockaddr *)&address, sizeof(address)) < 0) {
            fprintf(stderr, "p2l-app: request USB baseline reset: %s\n", strerror(errno));
            usb_retry_at = now_ms() + RETRY_MS;
        } else { usb_waiting = true; usb_deadline = now_ms() + 1000; }
    }
    return fd;
}
static void usb_reply(int fd) {
    char response[256]; struct sockaddr_un peer = {0}; socklen_t size = sizeof(peer);
    ssize_t count = recvfrom(fd, response, sizeof(response) - 1, 0, (struct sockaddr *)&peer, &size);
    if (count < 0) { if (errno != EAGAIN) perror("p2l-app receive USB reset reply"); return; }
    response[count] = 0;
    if (size > sizeof(peer) || size <= sizeof(peer.sun_family) || peer.sun_family != AF_UNIX ||
        peer.sun_path[sizeof(peer.sun_path) - 1] != 0 || strcmp(peer.sun_path, USB_CONTROL)) {
        event("rejected USB reset reply from unexpected peer"); return;
    }
    if (!usb_pending) return;
    usb_waiting = false;
    if (strstr(response, "\"ok\":true")) { usb_pending = false; event("USB baseline restored; fresh AOA handshake is available"); }
    else { event("USB manager could not restore baseline; retrying transaction"); usb_retry_at = now_ms() + RETRY_MS; }
}
// Save only on an actual unexpected exit; Web does not need a background sampler.
static void save_abnormal_exit(pid_t exited_pid) {
    if (!business) return;
    if (mkdir(DIAGNOSTIC_DIR, 0700) < 0 && errno != EEXIST) {
        perror("p2l-app create abnormal-exit summary directory"); return;
    }
    char boot_id[40] = {0};
    int boot = open("/proc/sys/kernel/random/boot_id", O_RDONLY | O_CLOEXEC);
    if (boot < 0) { perror("p2l-app read boot ID for exit summary"); return; }
    ssize_t count = read(boot, boot_id, 36); close_fd(boot);
    if (count < 0) { perror("p2l-app read boot ID for exit summary"); return; }
    if (count != 36) { fprintf(stderr,"p2l-app: cannot read complete boot ID for exit summary (%zd bytes)\n",count); return; }
    char summary[512];
    int length = snprintf(summary,sizeof(summary),"{\"boot_id\":\"%s\",\"pid\":%d,\"generation\":%llu,\"last_exit\":%d,\"exited_monotonic_ms\":%lld}\n",boot_id,exited_pid,generation,last_exit,exited_ms);
    const char *temporary = DIAGNOSTIC_DIR "/app-exit.tmp";
    int fd = open(temporary,O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC,0600);
    if (fd < 0) { perror("p2l-app open abnormal-exit summary"); return; }
    size_t done = 0;
    bool ok = true;
    while (done < (size_t)length) {
        ssize_t n = write(fd,summary+done,(size_t)length-done);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { if (!n) errno = EIO; perror("p2l-app write abnormal-exit summary"); ok = false; break; }
        done += (size_t)n;
    }
    if (ok && fsync(fd) < 0) { perror("p2l-app sync abnormal-exit summary"); ok = false; }
    close_fd(fd);
    if (ok && rename(DIAGNOSTIC_DIR "/app-last-exit.json",DIAGNOSTIC_DIR "/app-previous-exit.json") < 0 && errno != ENOENT) {
        perror("p2l-app rotate abnormal-exit summary"); ok = false;
    }
    if (ok && rename(temporary,DIAGNOSTIC_DIR "/app-last-exit.json") < 0) {
        perror("p2l-app install abnormal-exit summary"); ok = false;
    }
    if (!ok && unlink(temporary) < 0 && errno != ENOENT) perror("p2l-app remove incomplete exit summary");
    if (ok) {
        fd = open(DIAGNOSTIC_DIR,O_DIRECTORY | O_RDONLY | O_CLOEXEC);
        if (fd < 0) perror("p2l-app open summary directory for sync");
        else { if (fsync(fd) < 0) perror("p2l-app sync summary directory"); close_fd(fd); }
    }
}
static void on_signal(int signal_number) { quitting = signal_number; }
static int supervise(void) {
    struct stat st;
    log_fd = open(LOG_PATH, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
    if (log_fd < 0 || fstat(log_fd, &st) < 0) fail("open app log");
    log_size = (size_t)st.st_size;
    int lock = open(STATE_DIR "/app.lock", O_WRONLY | O_CREAT | O_CLOEXEC, 0600);
    if (lock < 0 || flock(lock, LOCK_EX | LOCK_NB) < 0) fail("lock single app supervisor");
    int usb = usb_client_socket();
    int server = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (server < 0) fail("create app control socket");
    struct sockaddr_un address = { .sun_family = AF_UNIX };
    strcpy(address.sun_path, CONTROL);
    // Only PID1 runs this owner. Remove a stale socket left by its previous exit.
    if (unlink(CONTROL) < 0 && errno != ENOENT) fail("remove stale app control socket");
    if (bind(server, (struct sockaddr *)&address, sizeof(address)) < 0 || chmod(CONTROL, 0600) < 0 || listen(server, 4) < 0) fail("bind app control socket");
    struct sigaction action = { .sa_handler = on_signal };
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGTERM, &action, NULL) < 0 || sigaction(SIGINT, &action, NULL) < 0) fail("install supervisor signal handler");
    if (access(BUSINESS_MARKER, F_OK) == 0) business = true;
    else if (errno != ENOENT) fail("read business package marker " BUSINESS_MARKER);
    desired = business && can_start() == 0;
    event(desired ? "supervisor ready; business autostart waits for USB baseline" : "supervisor ready; application initially stopped");
    for (;;) {
        if (quitting) { desired = false; stop_child(); }
        if (output_fd >= 0) drain_output();
        if (!child && output_fd >= 0 && now_ms() >= drain_until) {
            event("application exited but output did not reach EOF within 1 second; closing retained pipe");
            close_fd(output_fd); output_fd = -1;
        }
        if (child) {
            int status;
            pid_t reaped = waitpid(child, &status, WNOHANG);
            if (reaped < 0) fail("waitpid owned application");
            if (reaped == child) {
                // Reap the leader before allowing a new application. Remove any owned descendants.
                if (kill(-child, SIGKILL) < 0 && errno != ESRCH) fail("cleanup application descendants");
                exited_ms = now_ms();
                if (!stopping && desired) crash_count++;
                last_exit = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
                if (!stopping && desired) save_abnormal_exit(child);
                char message[96]; snprintf(message, sizeof(message), "application exited (%d)", last_exit); event(message);
                child = 0; stopping = false; usb_pending = true; usb_waiting = false; usb_retry_at = 0; retry_at = now_ms() + RETRY_MS;
                drain_until = now_ms() + 1000;
                if (output_fd >= 0) drain_output();
            } else if (stopping && now_ms() >= stop_at) {
                event("application did not exit after SIGTERM; escalating to SIGKILL");
                if (kill(-child, SIGKILL) < 0 && errno != ESRCH) fail("SIGKILL application");
                stop_at = now_ms() + STOP_MS;
            }
        }
        usb = maintain_usb(usb);
        if (quitting && !child) break;
        if (desired && !child && output_fd < 0 && !usb_pending && now_ms() >= retry_at &&
            (!business || access(NETWORK_READY, F_OK) == 0)) start_child();
        struct pollfd fds[3] = {{ .fd = server, .events = POLLIN }, { .fd = output_fd, .events = POLLIN }, { .fd = usb, .events = POLLIN }};
        int result = poll(fds, 3, 100);
        if (result < 0 && errno != EINTR) fail("poll supervisor");
        if (result > 0 && (fds[0].revents & POLLIN)) command(server);
        if (result > 0 && (fds[2].revents & POLLIN)) usb_reply(usb);
    }
    close_fd(server); close_fd(usb); close_fd(lock); close_fd(log_fd);
    if (unlink(CONTROL) < 0) fail("unlink app control socket");
    return 0;
}
static int control(const char *request) {
    int fd = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0);
    if (fd < 0) fail("create app client");
    struct sockaddr_un address = { .sun_family = AF_UNIX };
    strcpy(address.sun_path, CONTROL);
    if (connect(fd, (struct sockaddr *)&address, sizeof(address)) < 0) fail("connect app supervisor");
    if (send(fd, request, strlen(request), MSG_NOSIGNAL) < 0) fail("send app command");
    struct pollfd p = { .fd = fd, .events = POLLIN };
    int result;
    do { result = poll(&p, 1, 1500); } while (result < 0 && errno == EINTR);
    if (result <= 0) { if (!result) errno = ETIMEDOUT; fail("wait app response"); }
    char response[512]; ssize_t count = recv(fd, response, sizeof(response), 0);
    if (count <= 0) { if (!count) errno = EPIPE; fail("read app response"); }
    write_bytes(STDOUT_FILENO, response, (size_t)count); close_fd(fd);
    return 0;
}
int main(int argc, char **argv) {
    if (argc != 2) { fprintf(stderr, "usage: p2l-app --supervise|start|stop|restart|status\n"); return 2; }
    if (!strcmp(argv[1], "--supervise")) return supervise();
    if (!strcmp(argv[1], "start") || !strcmp(argv[1], "stop") || !strcmp(argv[1], "restart") || !strcmp(argv[1], "status")) return control(argv[1]);
    fprintf(stderr, "p2l-app: unknown command %s\n", argv[1]); return 2;
}
