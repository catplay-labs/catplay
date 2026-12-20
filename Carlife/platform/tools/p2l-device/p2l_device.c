// SPDX-License-Identifier: GPL-2.0-only
#define _GNU_SOURCE
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <linux/ethtool.h>
#include <linux/sockios.h>
#include <net/if.h>
#include <dirent.h>
#include <fcntl.h>
#include <glob.h>
#include <unistd.h>
#include <errno.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#ifndef P2L_ROOT
#define P2L_ROOT ""
#endif
#define RUN P2L_ROOT "/run/p2l"
#define SYSTEM P2L_ROOT "/persist/system"
#define APP P2L_ROOT "/usr/sbin/p2l-app"
#define LIMIT 65536
#define WIFI_PASSWORD_MAX 63

static void die(const char *format, ...) {
    va_list args;
    fprintf(stderr, "p2l-device: ");
    va_start(args, format); vfprintf(stderr, format, args); va_end(args);
    fputc('\n', stderr); exit(1);
}
static void syserr(const char *operation, const char *path) {
    die("%s %s: %s", operation, path, strerror(errno));
}
static void checked_close(int fd) {
    if (close(fd) < 0) syserr("close", "file descriptor");
}
static void write_all(int fd, const char *bytes, size_t size) {
    while (size) {
        ssize_t n = write(fd, bytes, size);
        if (n < 0) { if (errno == EINTR) continue; syserr("write", "file descriptor"); }
        if (!n) die("write file descriptor: zero-length write");
        bytes += n; size -= (size_t)n;
    }
}
static void sync_fd(int fd, const char *path) {
    if (fsync(fd) < 0) syserr("fsync", path);
}
static bool exists(const char *path) {
    struct stat st;
    if (lstat(path, &st) == 0) return true;
    if (errno == ENOENT) return false;
    syserr("lstat", path); return false;
}
static int open_dir(const char *path) {
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (fd < 0) syserr("open directory", path);
    return fd;
}
static void ensure_dir(const char *path, mode_t mode) {
    if (mkdir(path, mode) < 0 && errno != EEXIST) syserr("mkdir", path);
    int fd = open_dir(path);
    if (fchmod(fd, mode) < 0) syserr("chmod directory", path);
    checked_close(fd);
}
static size_t read_text_fd(int fd, const char *path, char *bytes, size_t maximum) {
    size_t used = 0;
    while (used <= maximum) {
        ssize_t n = read(fd, bytes + used, maximum + 1 - used);
        if (n < 0) { if (errno == EINTR) continue; syserr("read", path); }
        if (!n) break;
        used += (size_t)n;
        if (used > maximum) die("read %s: exceeds %zu bytes", path, maximum);
    }
    if (memchr(bytes, 0, used)) die("read %s: embedded NUL", path);
    bytes[used] = 0;
    return used;
}
// Missing optional files are state, not I/O failures. All other errors are fatal.
static char *read_file(const char *path, size_t maximum, bool optional, size_t *length) {
    int fd = open(path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK);
    if (fd < 0) {
        if (optional && errno == ENOENT) return NULL;
        syserr("open", path);
    }
    struct stat st;
    if (fstat(fd, &st) < 0) syserr("fstat", path);
    if (!S_ISREG(st.st_mode)) die("read %s: expected regular file", path);
    char *bytes = malloc(maximum + 1);
    if (!bytes) syserr("allocate for", path);
    size_t used = read_text_fd(fd, path, bytes, maximum);
    checked_close(fd);
    if (length) *length = used;
    return bytes;
}
static void atomic_file(const char *directory, const char *name, const char *data, size_t size) {
    int dir = open_dir(directory);
    char temporary[96];
    static unsigned sequence;
    snprintf(temporary, sizeof(temporary), ".%s.%ld.%u", name, (long)getpid(), ++sequence);
    int fd = openat(dir, temporary, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (fd < 0) syserr("create atomic temporary file in", directory);
    write_all(fd, data, size); sync_fd(fd, temporary); checked_close(fd);
    if (renameat(dir, temporary, dir, name) < 0) syserr("rename atomic file in", directory);
    sync_fd(dir, directory); checked_close(dir);
}
static void atomic_text(const char *directory, const char *name, const char *text) {
    atomic_file(directory, name, text, strlen(text));
}
static void unlink_optional(const char *path) {
    if (unlink(path) < 0 && errno != ENOENT) syserr("unlink", path);
}
static void require_persist(void) {
    if (!exists(RUN "/persist-ready")) die("persistent state unavailable: " RUN "/persist-ready is absent");
    ensure_dir(SYSTEM, 0700);
}
static void read_sid(char sid[33]) {
    glob_t matches = {0};
    int rc = glob(P2L_ROOT "/sys/bus/nvmem/devices/sunxi-sid*/nvmem", 0, NULL, &matches);
    if (rc != 0 && rc != GLOB_NOMATCH) die("glob public SID providers: error %d", rc);
    if (matches.gl_pathc != 1) die("public SID: expected exactly one sunxi-sid provider, found %zu", matches.gl_pathc);
    int fd = open(matches.gl_pathv[0], O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
    if (fd < 0) syserr("open public SID", matches.gl_pathv[0]);
    uint8_t bytes[16]; size_t used = 0;
    while (used < sizeof(bytes)) {
        ssize_t n = read(fd, bytes + used, sizeof(bytes) - used);
        if (n < 0) { if (errno == EINTR) continue; syserr("read public SID", matches.gl_pathv[0]); }
        if (!n) die("public SID %s: fewer than 16 bytes", matches.gl_pathv[0]);
        used += (size_t)n;
    }
    checked_close(fd); globfree(&matches);
    bool zero = true, ones = true;
    for (size_t i = 0; i < sizeof(bytes); ++i) { zero &= bytes[i] == 0; ones &= bytes[i] == 255; }
    if (zero || ones) die("public SID: rejected all-zero/all-ff identity");
    for (size_t i = 0; i < 4; ++i) {
        const uint8_t *b = bytes + i * 4;
        uint32_t word = (uint32_t)b[0] | (uint32_t)b[1] << 8 | (uint32_t)b[2] << 16 | (uint32_t)b[3] << 24;
        snprintf(sid + i * 8, 9, "%08x", word);
    }
}
static void identity(const char *sid, char serial[41], char hostname[41]) {
    strcpy(serial, "LynxAir-"); strcpy(hostname, "lynxair-");
    for (size_t i = 0; i < 32; ++i) {
        serial[8 + i] = sid[i] >= 'a' && sid[i] <= 'f' ? sid[i] - 'a' + 'A' : sid[i];
        hostname[8 + i] = sid[i];
    }
    serial[40] = hostname[40] = 0;
}
static void validate_ascii(const char *field, const char *value, size_t minimum, size_t maximum) {
    size_t n = strlen(value); bool nonblank = false;
    if (n < minimum || n > maximum) die("%s: expected %zu..%zu printable ASCII bytes", field, minimum, maximum);
    for (size_t i = 0; i < n; ++i) {
        unsigned char c = (unsigned char)value[i];
        if (c < 32 || c > 126) die("%s: expected printable ASCII", field);
        nonblank |= c != ' ';
    }
    if (!nonblank) die("%s: whitespace-only value is invalid", field);
}
static char *read_name(const char *path) {
    char *name = read_file(path, 32, true, NULL);
    if (name) validate_ascii("device name", name, 1, 32);
    return name;
}
static char *read_password(const char *path) {
    char *password = read_file(path, WIFI_PASSWORD_MAX, true, NULL);
    if (password) validate_ascii("Wi-Fi password", password, 8, WIFI_PASSWORD_MAX);
    return password;
}
static void json_string(char *out, const char *text) {
    if (!text) { strcpy(out, "null"); return; }
    *out++ = '"';
    while (*text) {
        unsigned char c = (unsigned char)*text++;
        if (c == '"' || c == '\\') *out++ = '\\';
        *out++ = (char)c;
    }
    *out++ = '"'; *out = 0;
}
static unsigned hex_digit(char c) {
    if (c >= '0' && c <= '9') return (unsigned)(c - '0');
    if (c >= 'a' && c <= 'f') return (unsigned)(c - 'a' + 10);
    if (c >= 'A' && c <= 'F') return (unsigned)(c - 'A' + 10);
    die("factory MAC: invalid hex digit"); return 0;
}
static void format_mac(const uint8_t mac[6], char out[18]) {
    bool zero = true, ones = true;
    for (size_t i = 0; i < 6; ++i) { zero &= mac[i] == 0; ones &= mac[i] == 255; }
    if (zero || ones || (mac[0] & 3)) die("factory MAC: rejected zero/ff/multicast/locally administered address");
    snprintf(out, 18, "%02X:%02X:%02X:%02X:%02X:%02X", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
}
static void parse_mac(const char *text, char out[18]) {
    if (strlen(text) != 17) die("factory MAC: expected 17-byte colon-separated address");
    uint8_t mac[6];
    for (size_t i = 0; i < 6; ++i) {
        if (i < 5 && text[i * 3 + 2] != ':') die("factory MAC: missing separator");
        mac[i] = (uint8_t)(hex_digit(text[i * 3]) * 16 + hex_digit(text[i * 3 + 1]));
    }
    format_mac(mac, out);
}
#ifndef P2L_TEST_FACTORY_MAC
static void wifi_iface(char iface[IFNAMSIZ]) {
    char *config = read_file(P2L_ROOT "/etc/p2l/board.conf", 4096, false, NULL);
    unsigned found = 0;
    for (char *line = config; line && *line;) {
        char *next = strchr(line, '\n'); if (next) *next++ = 0;
        if (!strncmp(line, "P2L_WIFI_IFACE=", 15)) {
            const char *value = line + 15; size_t length = strlen(value);
            if (!length || length >= IFNAMSIZ) die("board.conf: invalid P2L_WIFI_IFACE length");
            for (size_t i = 0; i < length; ++i) {
                char c = value[i];
                if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
                      (c >= '0' && c <= '9') || c == '_' || c == '-' || c == '.')) die("board.conf: unsafe P2L_WIFI_IFACE");
            }
            strcpy(iface, value); ++found;
        }
        line = next;
    }
    free(config);
    if (found != 1) die("board.conf: expected one P2L_WIFI_IFACE assignment, found %u", found);
}
#endif
static void factory_mac(char out[18]) {
#ifdef P2L_TEST_FACTORY_MAC
    char *text = read_file(P2L_ROOT "/factory-mac", 17, false, NULL);
    parse_mac(text, out); free(text);
#else
    char iface[IFNAMSIZ]; wifi_iface(iface);
    int fd = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0) syserr("socket for factory MAC", iface);
    struct ethtool_perm_addr *data = calloc(1, sizeof(*data) + 6);
    if (!data) syserr("allocate permanent MAC request", iface);
    data->cmd = ETHTOOL_GPERMADDR; data->size = 6;
    struct ifreq request = {0}; strcpy(request.ifr_name, iface); request.ifr_data = (void *)data;
    if (ioctl(fd, SIOCETHTOOL, &request) < 0) syserr("ETHTOOL_GPERMADDR", iface);
    checked_close(fd);
    if (data->size != 6) die("ETHTOOL_GPERMADDR %s: expected 6 bytes, received %u", iface, data->size);
    format_mac(data->data, out); free(data);
#endif
}
// AIC's SDIO driver reports 88:00:33:77:xx:xx as permanent even when
// it generated the last two bytes randomly. Keep the reported address for
// diagnostics, but use a local unicast address derived from the public SID.
static void network_identity(const char *sid, const char *mac, char name[13], bool apply) {
    if (strncmp(mac, "88:00:33:77:", 12)) {
        snprintf(name, 13, "LynxAir-%c%c%c%c", mac[12], mac[13], mac[15], mac[16]);
        return;
    }
    unsigned char addr[6] = {0x02};
    for (int i = 0; i < 5; ++i)
        addr[i + 1] = hex_digit(sid[22 + i * 2]) * 16 + hex_digit(sid[23 + i * 2]);
    snprintf(name, 13, "LynxAir-%02X%02X", addr[4], addr[5]);
    if (!apply) return;
#ifdef P2L_TEST_FACTORY_MAC
    char text[18];
    snprintf(text, sizeof(text), "%02X:%02X:%02X:%02X:%02X:%02X", addr[0], addr[1], addr[2], addr[3], addr[4], addr[5]);
    atomic_text(RUN, "test-wlan-address", text);
#else
    struct ifreq request = {0};
    wifi_iface(request.ifr_name);
    int fd = socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0) syserr("socket for WLAN address", request.ifr_name);
    if (ioctl(fd, SIOCGIFHWADDR, &request) < 0) syserr("read WLAN address", request.ifr_name);
    if (memcmp(request.ifr_hwaddr.sa_data, addr, sizeof(addr))) {
        memcpy(request.ifr_hwaddr.sa_data, addr, sizeof(addr));
        if (ioctl(fd, SIOCSIFHWADDR, &request) < 0) syserr("set SID-derived WLAN address", request.ifr_name);
    }
    checked_close(fd);
#endif
}
static void status(const char *sid, bool output) {
    char serial[41], hostname[41], normalized[18], def[13];
    identity(sid, serial, hostname);
    char *mac = read_file(RUN "/factory-mac", 17, true, NULL);
    if (mac) { parse_mac(mac, normalized); network_identity(sid, normalized, def, false); }
    char *current = read_name(RUN "/current-name");
    char *desired = exists(RUN "/persist-ready") ? read_name(SYSTEM "/device-name") : NULL;
    const char *requested = desired ? desired : (mac ? def : NULL);
    const char *pending = requested && (!current || strcmp(requested, current)) ? requested : NULL;
    char jmac[40], jdef[40], jcurrent[68], jpending[68], json[640];
    json_string(jmac, mac ? normalized : NULL); json_string(jdef, mac ? def : NULL);
    json_string(jcurrent, current); json_string(jpending, pending);
    snprintf(json, sizeof(json), "{\"device_id\":\"%s\",\"serial\":\"%s\",\"hostname\":\"%s\",\"factory_mac\":%s,\"default_name\":%s,\"current_name\":%s,\"pending_name\":%s,\"name_requires_reboot\":%s}\n",
             sid, serial, hostname, jmac, jdef, jcurrent, jpending, pending ? "true" : "false");
    atomic_text(RUN, "device.json", json);
    if (output) write_all(STDOUT_FILENO, json, strlen(json));
    free(mac); free(current); free(desired);
}
static void verify_identity(const char *name, const char *expected) {
    char path[256]; snprintf(path, sizeof(path), "%s/%s", SYSTEM, name);
    char *saved = read_file(path, 64, true, NULL);
    if (saved && strcmp(saved, expected)) die("persistent identity %s disagrees with public SID", path);
    if (!saved) atomic_text(SYSTEM, name, expected);
    free(saved);
}
// Every traversal is relative to a no-follow directory descriptor. Symlinks are
// unlinked as entries; neither the allowed roots nor descendants are followed.
static void remove_entry(int parent, const char *name) {
    struct stat st;
    if (fstatat(parent, name, &st, AT_SYMLINK_NOFOLLOW) < 0) syserr("stat reset entry", name);
    if (S_ISDIR(st.st_mode)) {
        int fd = openat(parent, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        if (fd < 0) syserr("open reset directory", name);
        DIR *directory = fdopendir(fd);
        if (!directory) syserr("fdopendir reset", name);
        for (;;) {
            errno = 0; struct dirent *entry = readdir(directory);
            if (!entry) { if (errno) syserr("readdir reset", name); break; }
            if (strcmp(entry->d_name, ".") && strcmp(entry->d_name, "..")) remove_entry(fd, entry->d_name);
        }
        sync_fd(fd, name);
        if (closedir(directory) < 0) syserr("closedir reset", name);
        if (unlinkat(parent, name, AT_REMOVEDIR) < 0) syserr("remove reset directory", name);
    } else if (unlinkat(parent, name, 0) < 0) syserr("unlink reset entry", name);
}
static void reset_contents(const char *name) {
    int parent = open_dir(P2L_ROOT "/persist");
    struct stat st;
    if (fstatat(parent, name, &st, AT_SYMLINK_NOFOLLOW) < 0) {
        if (errno == ENOENT) { checked_close(parent); return; }
        syserr("stat reset root", name);
    }
    if (!S_ISDIR(st.st_mode)) {
        if (unlinkat(parent, name, 0) < 0) syserr("unlink reset root", name);
    } else {
        int fd = openat(parent, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        if (fd < 0) syserr("open reset root", name);
        DIR *directory = fdopendir(fd);
        if (!directory) syserr("fdopendir reset root", name);
        for (;;) {
            errno = 0; struct dirent *entry = readdir(directory);
            if (!entry) { if (errno) syserr("readdir reset root", name); break; }
            if (strcmp(entry->d_name, ".") && strcmp(entry->d_name, "..")) remove_entry(fd, entry->d_name);
        }
        sync_fd(fd, name);
        if (closedir(directory) < 0) syserr("closedir reset root", name);
    }
    sync_fd(parent, name); checked_close(parent);
}
// An interrupted atomic_file can leave a password behind before renameat.
static void reset_wifi_password(void) {
    unlink_optional(SYSTEM "/wifi-password");
    int fd = open_dir(SYSTEM);
    DIR *directory = fdopendir(fd);
    if (!directory) syserr("fdopendir password reset", SYSTEM);
    for (;;) {
        errno = 0; struct dirent *entry = readdir(directory);
        if (!entry) { if (errno) syserr("readdir password reset", SYSTEM); break; }
        int end = 0;
        sscanf(entry->d_name, ".wifi-password.%*[0-9].%*[0-9]%n", &end);
        if (end && !entry->d_name[end] && unlinkat(fd, entry->d_name, 0) < 0)
            syserr("unlink password temporary file", entry->d_name);
    }
    sync_fd(fd, SYSTEM);
    if (closedir(directory) < 0) syserr("closedir password reset", SYSTEM);
}
static void early_init(const char *sid) {
    bool persistent = exists(RUN "/persist-ready");
    if (persistent) {
        require_persist();
        // Verify before deleting anything: a foreign identity must fail closed.
        verify_identity("device-id", sid); verify_identity("machine-id", sid);
        if (exists(SYSTEM "/factory-reset")) {
            reset_contents("p2l"); reset_contents("bluetooth"); reset_contents("diagnostics");
            unlink_optional(SYSTEM "/device-name");
            reset_wifi_password();
            unlink_optional(SYSTEM "/factory-reset");
            int fd = open_dir(SYSTEM); sync_fd(fd, SYSTEM); checked_close(fd);
        }
    }
    char *boot_name = persistent ? read_name(SYSTEM "/device-name") : NULL;
    char *password = persistent ? read_password(SYSTEM "/wifi-password") : NULL;
    if (boot_name) atomic_text(RUN, "boot-name", boot_name);
    else unlink_optional(RUN "/boot-name");
    if (password) atomic_text(RUN, "boot-wifi-password", password);
    else unlink_optional(RUN "/boot-wifi-password");
    free(boot_name); free(password);
    atomic_text(RUN, "name-snapshot-ready", "");
    char serial[41], hostname[41]; identity(sid, serial, hostname);
    atomic_text(RUN, "serial", serial); atomic_text(RUN, "hostname", hostname);
    status(sid, true);
}
static char *replace_tokens(const char *input, const char *token, const char *replacement, unsigned expected) {
    size_t token_size = strlen(token), replacement_size = strlen(replacement), count = 0;
    for (const char *p = input; (p = strstr(p, token)); p += token_size) ++count;
    if (count != expected) die("template %s: expected %u occurrences, found %zu", token, expected, count);
    size_t capacity = strlen(input) + count * replacement_size + 1;
    char *result = malloc(capacity);
    if (!result) syserr("allocate replacement for", token);
    char *out = result; const char *from = input, *next;
    while ((next = strstr(from, token))) {
        size_t prefix = (size_t)(next - from); memcpy(out, from, prefix); out += prefix;
        memcpy(out, replacement, replacement_size); out += replacement_size; from = next + token_size;
    }
    strcpy(out, from); return result;
}
// Replace only a line-start assignment after expanding name tokens. Names cannot
// introduce line breaks, and the inserted password is never scanned for tokens.
static char *replace_password(char *config, const char *key, const char *password) {
    size_t key_size = strlen(key);
    const char *value = NULL;
    for (const char *line = config; *line;) {
        if (!strncmp(line, key, key_size)) {
            if (value) die("template: duplicate %s assignment", key);
            value = line + key_size;
        }
        const char *next = strchr(line, '\n');
        if (!next) break;
        line = next + 1;
    }
    if (!value) die("template: missing %s assignment", key);
    const char *end = value + strcspn(value, "\n");
    char *result;
    if (asprintf(&result, "%.*s%s%s", (int)(value - config), config, password, end) < 0)
        syserr("allocate replacement for", key);
    free(config);
    return result;
}
static void network_init(const char *sid) {
    bool persistent = exists(RUN "/persist-ready");
    if (persistent || exists(P2L_ROOT "/etc/p2l/business")) require_persist();
    char mac[18], def[13]; factory_mac(mac); network_identity(sid, mac, def, true);
    if (!exists(RUN "/name-snapshot-ready")) die("early-init name snapshot is unavailable");
    char *current = read_name(RUN "/current-name");
    char *desired = read_name(RUN "/boot-name");
    // A service restart is still the same boot: do not apply a pending rename.
    const char *name = current ? current : (desired ? desired : def);
    char ssid[65], json_name[68];
    for (size_t i = 0; i < strlen(name); ++i) snprintf(ssid + i * 2, 3, "%02X", (unsigned char)name[i]);
    json_string(json_name, name);
    char *ap = read_file(P2L_ROOT "/usr/share/p2l/hostapd.conf.in", LIMIT, false, NULL);
    char *app = read_file(P2L_ROOT "/usr/share/p2l/catplay.conf.in", LIMIT, false, NULL);
    char *ap_out = replace_tokens(ap, "__P2L_SSID_HEX__", ssid, 1);
    char *app_out = replace_tokens(app, "__P2L_DEVICE_NAME_JSON__", json_name, 2);
    char *password = read_password(RUN "/boot-wifi-password");
    if (password) {
        char quoted[2 * WIFI_PASSWORD_MAX + 3];
        json_string(quoted, password);
        ap_out = replace_password(ap_out, "wpa_passphrase=", password);
        app_out = replace_password(app_out, "password = ", quoted);
        free(password);
    }
    // Validate both templates before replacing either live configuration.
    atomic_text(RUN, "hostapd.conf", ap_out); atomic_text(RUN, "catplay.conf", app_out);
    atomic_text(RUN, "factory-mac", mac); atomic_text(RUN, "current-name", name);
    status(sid, false); atomic_text(RUN, "network-ready", "");
    free(current); free(desired); free(ap); free(app); free(ap_out); free(app_out);
}
static long long monotonic_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0) syserr("clock_gettime", "reset-app");
    return (long long)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}
static void app_command(const char *command, char response[1024]) {
    int pipes[2];
    if (pipe2(pipes, O_CLOEXEC) < 0) syserr("pipe", "p2l-app response");
    pid_t child = fork();
    if (child < 0) syserr("fork", "p2l-app");
    if (!child) {
        if (close(pipes[0]) < 0 || dup2(pipes[1], STDOUT_FILENO) < 0 || close(pipes[1]) < 0) {
            fprintf(stderr, "p2l-device: redirect p2l-app %s: %s\n", command, strerror(errno)); _exit(126);
        }
        execl(APP, APP, command, (char *)NULL);
        fprintf(stderr, "p2l-device: exec %s %s: %s\n", APP, command, strerror(errno)); _exit(127);
    }
    checked_close(pipes[1]);
    size_t used = 0;
    for (;;) {
        ssize_t n = read(pipes[0], response + used, 1023 - used);
        if (n < 0) { if (errno == EINTR) continue; syserr("read", "p2l-app response"); }
        if (!n) break;
        used += (size_t)n;
        if (used == 1023) die("p2l-app %s: response exceeds 1022 bytes", command);
    }
    response[used] = 0; checked_close(pipes[0]);
    int result;
    while (waitpid(child, &result, 0) < 0) { if (errno != EINTR) syserr("waitpid", "p2l-app"); }
    if (!WIFEXITED(result) || WEXITSTATUS(result)) die("p2l-app %s failed (wait status %d)", command, result);
    // The owned p2l-app emits a flat JSON object. Validate its success and pid
    // fields instead of treating command exit status as action acceptance.
    if (!strstr(response, "\"ok\":true")) die("p2l-app %s rejected action: %s", command, response);
}
static long app_pid(const char *response) {
    const char *field = strstr(response, "\"pid\":");
    if (!field) die("p2l-app status: missing pid: %s", response);
    field += 6; char *end; errno = 0;
    long pid = strtol(field, &end, 10);
    if (errno || field == end || pid < 0 || (*end != ',' && *end != '}')) die("p2l-app status: invalid pid: %s", response);
    return pid;
}
static void reset_app(void) {
    require_persist();
    char response[1024]; app_command("stop", response);
    long long deadline = monotonic_ms() + 10000;
    for (;;) {
        app_command("status", response);
        if (!app_pid(response)) break;
        if (monotonic_ms() >= deadline) die("reset-app: application did not stop within 10 seconds; configuration preserved");
        struct timespec delay = { .tv_nsec = 100000000 };
        while (nanosleep(&delay, &delay) < 0) { if (errno != EINTR) syserr("nanosleep", "reset-app stop wait"); }
    }
    // Do not traverse a substituted app directory, even for the single allowed file.
    int dir = open(P2L_ROOT "/persist/p2l", O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (dir < 0 && errno != ENOENT) syserr("open reset-app directory", P2L_ROOT "/persist/p2l");
    if (dir >= 0) {
        if (unlinkat(dir, "carlife.toml", 0) < 0 && errno != ENOENT) syserr("unlink reset-app", "carlife.toml");
        sync_fd(dir, "reset-app p2l directory"); checked_close(dir);
    }
    app_command("start", response);
    const char *json = "{\"ok\":true,\"app_reset\":true}\n";
    write_all(STDOUT_FILENO, json, strlen(json));
}
int main(int argc, char **argv) {
    if (argc < 2) die("usage: p2l-device early-init|network-init|status|set-name NAME|set-wifi-password|request-factory-reset|reset-app|serial|hostname");
    const char *command = argv[1];
    bool set_name = !strcmp(command, "set-name");
    bool set_password = !strcmp(command, "set-wifi-password");
    if (argc != (set_name ? 3 : 2)) die("%s: unexpected argument count", command);
    if (!strcmp(command, "serial") || !strcmp(command, "hostname")) {
        char sid[33], serial[41], hostname[41]; read_sid(sid); identity(sid, serial, hostname);
        const char *value = !strcmp(command, "serial") ? serial : hostname;
        write_all(STDOUT_FILENO, value, strlen(value)); write_all(STDOUT_FILENO, "\n", 1); return 0;
    }
    if (strcmp(command, "early-init") && strcmp(command, "network-init") && strcmp(command, "status") &&
        !set_name && !set_password && strcmp(command, "request-factory-reset") && strcmp(command, "reset-app")) die("unknown command %s", command);
    char password[WIFI_PASSWORD_MAX + 1];
    if (set_password) {
        read_text_fd(STDIN_FILENO, "Wi-Fi password from stdin", password, WIFI_PASSWORD_MAX);
        validate_ascii("Wi-Fi password", password, 8, WIFI_PASSWORD_MAX);
    }
    ensure_dir(RUN, 0700);
    int lock = open(RUN "/device.lock", O_WRONLY | O_CREAT | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (lock < 0 || flock(lock, LOCK_EX) < 0) syserr("lock", RUN "/device.lock");
    if (!strcmp(command, "reset-app")) reset_app();
    else {
        // A failed boot re-run must not leave an old readiness marker behind,
        // including failures in SID or persist prerequisites.
        if (!strcmp(command, "network-init")) unlink_optional(RUN "/network-ready");
        if (!strcmp(command, "early-init")) unlink_optional(RUN "/name-snapshot-ready");
        char sid[33]; read_sid(sid);
        if (!strcmp(command, "early-init")) early_init(sid);
        else if (!strcmp(command, "network-init")) network_init(sid);
        else if (!strcmp(command, "status")) status(sid, true);
        else if (set_name) {
            validate_ascii("device name", argv[2], 1, 32); require_persist(); atomic_text(SYSTEM, "device-name", argv[2]); status(sid, true);
        } else if (set_password) {
            require_persist(); atomic_text(SYSTEM, "wifi-password", password);
            const char *json = "{\"ok\":true}\n";
            write_all(STDOUT_FILENO, json, strlen(json));
        } else {
            require_persist(); atomic_text(SYSTEM, "factory-reset", "requested\n");
            const char *json = "{\"ok\":true,\"factory_reset_pending\":true}\n";
            write_all(STDOUT_FILENO, json, strlen(json));
        }
    }
    checked_close(lock); return 0;
}
