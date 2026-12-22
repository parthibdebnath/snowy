/* snowy-guard: run a command that cannot permanently delete existing data.
 *
 *   snowy guard COMMAND [ARGS...]
 *
 * The command (and everything it starts) runs under a seccomp filter which hands these
 * system calls to a supervisor process:
 *
 *   unlink*            files that existed before the command started are moved to the Trash;
 *                      files the command made itself are deleted normally
 *   rename* over file, the previous version of the file is put in the Trash first
 *   O_TRUNC, truncate
 *
 * Nothing in a Trash directory can be deleted or overwritten. no_new_privs is set, so sudo and
 * other setuid programs cannot raise privileges. Anything that cannot be checked is refused.
 *
 * Not covered: programs that overwrite a file's bytes in place without truncating it, and work
 * done by other, already running programs (for example over D-Bus). policy.py handles those.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/openat2.h>
#include <linux/seccomp.h>
#include <poll.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef __x86_64__
#error "snowy-guard supports x86_64 only"
#endif

#define BACKUP_LIMIT (256LL * 1024 * 1024)
#define MAXP (PATH_MAX * 2)

static struct timespec started;
static char home_trash[PATH_MAX];
static ino_t own_mnt_ns;

/* ---- seccomp filter ---------------------------------------------------------------- */

#define LOAD(f) BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, f))
#define ARG_LO(n) BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[n]))
#define ARG_HI(n) BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[n]) + 4)
#define RET(v) BPF_STMT(BPF_RET | BPF_K, (v))
#define JEQ(v, t, f) BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, (v), (t), (f))
#define JSET(v, t, f) BPF_JUMP(BPF_JMP | BPF_JSET | BPF_K, (v), (t), (f))
#define NOTIFY(nr) JEQ((nr), 0, 1), RET(SECCOMP_RET_USER_NOTIF)
#define NOTIFY_IF_TRUNC(nr, arg) \
  JEQ((nr), 0, 4), ARG_LO(arg), JSET(O_TRUNC, 0, 1), RET(SECCOMP_RET_USER_NOTIF), RET(SECCOMP_RET_ALLOW)
#define REFUSE(nr, err) JEQ((nr), 0, 1), RET(SECCOMP_RET_ERRNO | (err))

static int install_filter(void) {
  struct sock_filter code[] = {
      LOAD(arch),
      JEQ(AUDIT_ARCH_X86_64, 1, 0),
      RET(SECCOMP_RET_ERRNO | ENOSYS),
      LOAD(nr),
      BPF_JUMP(BPF_JMP | BPF_JGE | BPF_K, 0x40000000, 0, 1), /* x32 calls */
      RET(SECCOMP_RET_ERRNO | ENOSYS),
      NOTIFY(SYS_unlink),
      NOTIFY(SYS_unlinkat),
      NOTIFY(SYS_rename),
      NOTIFY(SYS_renameat),
      NOTIFY(SYS_renameat2),
      NOTIFY(SYS_truncate),
      NOTIFY(SYS_creat),
      NOTIFY(SYS_openat2),
      REFUSE(SYS_io_uring_setup, ENOSYS), /* io_uring can unlink without a system call */
      NOTIFY_IF_TRUNC(SYS_open, 1),
      NOTIFY_IF_TRUNC(SYS_openat, 2),
      /* ftruncate(fd, 0) */
      JEQ(SYS_ftruncate, 0, 5),
      ARG_LO(1),
      JEQ(0, 0, 3),
      ARG_HI(1),
      JEQ(0, 0, 1),
      RET(SECCOMP_RET_USER_NOTIF),
      RET(SECCOMP_RET_ALLOW),
  };
  struct sock_fprog prog = {.len = sizeof code / sizeof *code, .filter = code};
  if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)) return -1;
  return (int)syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_NEW_LISTENER, &prog);
}

static int send_fd(int sock, int fd) {
  char byte = 'x', ctl[CMSG_SPACE(sizeof(int))] = {0};
  struct iovec io = {&byte, 1};
  struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = ctl, .msg_controllen = sizeof ctl};
  struct cmsghdr *c = CMSG_FIRSTHDR(&m);
  c->cmsg_level = SOL_SOCKET;
  c->cmsg_type = SCM_RIGHTS;
  c->cmsg_len = CMSG_LEN(sizeof(int));
  memcpy(CMSG_DATA(c), &fd, sizeof fd);
  return sendmsg(sock, &m, 0) == 1 ? 0 : -1;
}

static int recv_fd(int sock) {
  char byte, ctl[CMSG_SPACE(sizeof(int))] = {0};
  struct iovec io = {&byte, 1};
  struct msghdr m = {.msg_iov = &io, .msg_iovlen = 1, .msg_control = ctl, .msg_controllen = sizeof ctl};
  if (recvmsg(sock, &m, MSG_CMSG_CLOEXEC) != 1) return -1;
  struct cmsghdr *c = CMSG_FIRSTHDR(&m);
  if (!c || c->cmsg_type != SCM_RIGHTS) return -1;
  int fd;
  memcpy(&fd, CMSG_DATA(c), sizeof fd);
  return fd;
}

/* ---- paths --------------------------------------------------------------------------- */

static int read_mem(pid_t pid, uint64_t addr, void *buf, size_t len, int is_string) {
  char p[64];
  snprintf(p, sizeof p, "/proc/%d/mem", pid);
  int fd = open(p, O_RDONLY | O_CLOEXEC);
  if (fd < 0) return -1;
  size_t got = 0;
  while (got < len) {
    /* Stop at page boundaries: the string may end just before unmapped memory. */
    size_t n = 4096 - ((addr + got) & 4095);
    if (n > len - got) n = len - got;
    ssize_t r = pread(fd, (char *)buf + got, n, (off_t)(addr + got));
    if (r <= 0) break;
    if (is_string && memchr((char *)buf + got, 0, (size_t)r)) {
      close(fd);
      return 0;
    }
    got += (size_t)r;
  }
  close(fd);
  return !is_string && got == len ? 0 : -1;
}

/* Turns (dirfd, path in the caller's memory) into an absolute path whose directory part has no
 * symlinks. With follow, a final symlink is resolved too. Returns 0 or an errno. */
static int resolve(pid_t pid, int dirfd, uint64_t addr, int follow, char out[MAXP]) {
  char raw[PATH_MAX], joined[MAXP + 64], real[PATH_MAX];
  if (read_mem(pid, addr, raw, sizeof raw, 1)) return EPERM;
  if (!raw[0]) return ENOENT;
  if (!strncmp(raw, "/proc/self/", 11)) snprintf(joined, sizeof joined, "/proc/%d/%s", pid, raw + 11);
  else if (raw[0] == '/') snprintf(joined, sizeof joined, "%s", raw);
  else if (dirfd == AT_FDCWD) snprintf(joined, sizeof joined, "/proc/%d/cwd/%s", pid, raw);
  else snprintf(joined, sizeof joined, "/proc/%d/fd/%d/%s", pid, dirfd, raw);

  if (follow && realpath(joined, real)) {
    snprintf(out, MAXP, "%s", real);
    return 0;
  }
  size_t n = strlen(joined);
  while (n > 1 && joined[n - 1] == '/') joined[--n] = 0;
  char *slash = strrchr(joined, '/');
  char base[NAME_MAX + 2];
  if (strlen(slash + 1) > NAME_MAX) return ENAMETOOLONG;
  strcpy(base, slash + 1);
  if (!strcmp(base, ".") || !strcmp(base, "..")) return EINVAL;
  slash[slash == joined ? 1 : 0] = 0;
  if (!realpath(joined, real)) return errno;
  snprintf(out, MAXP, "%s/%s", strcmp(real, "/") ? real : "", base);
  return 0;
}

static int in_trash(const char *path) {
  size_t n = strlen(home_trash);
  if (!strncmp(path, home_trash, n) && (path[n] == '/' || !path[n])) return 1;
  char top[32];
  snprintf(top, sizeof top, "/.Trash-%u", getuid());
  return strstr(path, top) != NULL || strstr(path, "/.Trash/") != NULL;
}

/* A .trashinfo record may go once the file it describes has been restored. */
static int is_stale_trashinfo(const char *path) {
  const char *info = strstr(path, "/info/"), *end = strrchr(path, '.');
  if (!info || !end || end < info || strcmp(end, ".trashinfo")) return 0;
  char file[MAXP];
  struct stat st;
  snprintf(file, sizeof file, "%.*s/files/%.*s", (int)(info - path), path, (int)(end - info - 6), info + 6);
  return lstat(file, &st) && errno == ENOENT;
}

static int made_by_command(const char *path) {
  struct statx sx;
  if (statx(AT_FDCWD, path, AT_SYMLINK_NOFOLLOW, STATX_BTIME, &sx) || !(sx.stx_mask & STATX_BTIME)) return 0;
  return sx.stx_btime.tv_sec > started.tv_sec ||
         (sx.stx_btime.tv_sec == started.tv_sec && sx.stx_btime.tv_nsec >= started.tv_nsec);
}

/* ---- trash --------------------------------------------------------------------------- */

static int mkdirs(const char *path) {
  char p[MAXP];
  snprintf(p, sizeof p, "%s", path);
  for (char *s = p + 1; *s; s++)
    if (*s == '/') {
      *s = 0;
      mkdir(p, 0700);
      *s = '/';
    }
  return mkdir(p, 0700) && errno != EEXIST ? -1 : 0;
}

static int copy_file(const char *from, const char *to) {
  int in = open(from, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
  if (in < 0) return -1;
  int out = open(to, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
  int ok = out >= 0;
  char buf[65536];
  ssize_t n = 0;
  while (ok && (n = read(in, buf, sizeof buf)) > 0)
    for (ssize_t w, at = 0; at < n; at += w)
      if ((w = write(out, buf + at, (size_t)(n - at))) <= 0) {
        ok = 0;
        break;
      }
  if (n < 0) ok = 0;
  close(in);
  if (out >= 0 && close(out)) ok = 0;
  if (!ok && out >= 0) unlink(to);
  return ok ? 0 : -1;
}

enum how { MOVE, LINK, COPY };

static int trash_into(const char *trash, const char *path, const struct stat *st, enum how how) {
  char files[MAXP], info[MAXP], dest[MAXP + 64], rec[MAXP + 64], text[MAXP * 3 + 128];
  snprintf(files, sizeof files, "%s/files", trash);
  snprintf(info, sizeof info, "%s/info", trash);
  if (mkdirs(files) || mkdirs(info)) return -1;

  const char *base = strrchr(path, '/') + 1;
  int fd = -1;
  for (int i = 1; i < 100000 && fd < 0; i++) {
    char name[NAME_MAX + 64];
    if (i == 1) snprintf(name, sizeof name, "%.200s", base);
    else snprintf(name, sizeof name, "%.200s.%d", base, i);
    snprintf(dest, sizeof dest, "%s/%s", files, name);
    snprintf(rec, sizeof rec, "%s/%s.trashinfo", info, name);
    struct stat t;
    if (!lstat(dest, &t)) continue;
    fd = open(rec, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0 && errno != EEXIST) return -1;
  }
  if (fd < 0) return -1;

  int n = snprintf(text, sizeof text, "[Trash Info]\nPath=");
  for (const unsigned char *c = (const unsigned char *)path; *c; c++)
    if ((*c >= 'a' && *c <= 'z') || (*c >= 'A' && *c <= 'Z') || (*c >= '0' && *c <= '9') || strchr("/-_.~", *c))
      text[n++] = (char)*c;
    else
      n += sprintf(text + n, "%%%02X", *c);
  time_t now = time(NULL);
  struct tm tm;
  localtime_r(&now, &tm);
  n += (int)strftime(text + n, 64, "\nDeletionDate=%Y-%m-%dT%H:%M:%S\n", &tm);
  int ok = write(fd, text, (size_t)n) == n;
  if (close(fd)) ok = 0;

  if (ok) {
    int small = S_ISREG(st->st_mode) && st->st_size <= BACKUP_LIMIT;
    switch (how) {
      case MOVE:
        ok = !rename(path, dest) || (errno == EXDEV && small && !copy_file(path, dest) && !unlink(path));
        break;
      case LINK:
        ok = !link(path, dest) || (small && !copy_file(path, dest));
        break;
      case COPY:
        ok = small && !copy_file(path, dest);
        break;
    }
  }
  if (!ok) unlink(rec);
  return ok ? 0 : -1;
}

/* Uses the home Trash, or the drive's own Trash for files on another file system. */
static int to_trash(const char *path, const struct stat *st, enum how how) {
  struct stat t;
  mkdirs(home_trash);
  if (!stat(home_trash, &t) && t.st_dev != st->st_dev) {
    char top[MAXP], parent[MAXP], trash[MAXP + 32];
    snprintf(top, sizeof top, "%s", path);
    *strrchr(top, '/') = 0;
    for (;;) {
      snprintf(parent, sizeof parent, "%s", top);
      char *s = strrchr(parent, '/');
      if (!s) break;
      *s = 0;
      if (stat(parent[0] ? parent : "/", &t) || t.st_dev != st->st_dev) break;
      strcpy(top, parent);
    }
    snprintf(trash, sizeof trash, "%s/.Trash-%u", top, getuid());
    if (!trash_into(trash, path, st, how)) return 0;
  }
  return trash_into(home_trash, path, st, how);
}

/* ---- decisions: return 0 to let the call proceed, or an errno --------------------------- */

static int before_overwrite(const char *path, enum how how) {
  struct stat st;
  if (stat(path, &st) || !S_ISREG(st.st_mode)) return 0;
  if (in_trash(path)) return EPERM;
  if (st.st_size == 0 || made_by_command(path)) return 0;
  /* Bookkeeping that programs rewrite constantly and can rebuild. */
  if (strstr(path, "/.git/") || strstr(path, "/.cache/")) return 0;
  if (!strncmp(path, "/proc/", 6) || !strncmp(path, "/sys/", 5)) return 0;
  if (access(path, W_OK) && how == COPY) return 0; /* the call will fail by itself */
  return to_trash(path, &st, how) ? EPERM : 0;
}

/* Performs the deletion here and returns its errno. */
static int do_unlink(const char *path) {
  struct stat st;
  if (lstat(path, &st)) return errno;
  if (S_ISDIR(st.st_mode)) return EISDIR;
  if (in_trash(path)) {
    if (!is_stale_trashinfo(path)) return EPERM;
  } else if ((S_ISREG(st.st_mode) || S_ISLNK(st.st_mode)) && !made_by_command(path)) {
    return to_trash(path, &st, MOVE) ? EPERM : 0;
  }
  return unlink(path) ? errno : 0;
}

static int same_mount_ns(pid_t pid) {
  char p[64];
  struct stat st;
  snprintf(p, sizeof p, "/proc/%d/ns/mnt", pid);
  return !stat(p, &st) && st.st_ino == own_mnt_ns;
}

/* Sets *done when the call has been carried out here and must not run again. */
static int decide(int fd, const struct seccomp_notif *q, int *done) {
  const __u64 *a = q->data.args;
  pid_t pid = (pid_t)q->pid;
  char path[MAXP], from[MAXP];
  struct stat s1, s2;
  int err, nr = q->data.nr;

  if (!same_mount_ns(pid)) return EPERM;

  switch (nr) {
    case SYS_unlink:
    case SYS_unlinkat: {
      int at = nr == SYS_unlinkat;
      if (at && ((int)a[2] & AT_REMOVEDIR)) return 0; /* only ever removes empty directories */
      if ((err = resolve(pid, at ? (int)a[0] : AT_FDCWD, a[at], 0, path))) return err;
      if (ioctl(fd, SECCOMP_IOCTL_NOTIF_ID_VALID, &q->id)) return EPERM;
      *done = 1;
      return do_unlink(path);
    }
    case SYS_rename:
    case SYS_renameat:
    case SYS_renameat2: {
      int at = nr != SYS_rename;
      if (nr == SYS_renameat2 && (a[4] & 3)) return 0; /* NOREPLACE and EXCHANGE lose nothing */
      if ((err = resolve(pid, at ? (int)a[0] : AT_FDCWD, a[at], 0, from))) return err;
      if ((err = resolve(pid, at ? (int)a[2] : AT_FDCWD, a[at ? 3 : 1], 0, path))) return err;
      if (lstat(from, &s1)) return errno;
      if (lstat(path, &s2) || (s1.st_dev == s2.st_dev && s1.st_ino == s2.st_ino)) return 0;
      if (s1.st_dev != s2.st_dev) return 0; /* fails with EXDEV; nothing is replaced */
      return S_ISREG(s2.st_mode) ? before_overwrite(path, LINK) : 0;
    }
    case SYS_ftruncate:
      snprintf(from, sizeof from, "/proc/%d/fd/%d", pid, (int)a[0]);
      if (stat(from, &s1)) return errno;
      if (!S_ISREG(s1.st_mode) || s1.st_nlink == 0) return 0;
      if (!realpath(from, path)) return 0; /* memfd and similar: no file name */
      return before_overwrite(path, COPY);
    case SYS_openat2: {
      struct open_how how;
      if (read_mem(pid, a[2], &how, sizeof how, 0)) return EPERM;
      if (!(how.flags & O_TRUNC)) return 0;
      err = resolve(pid, (int)a[0], a[1], 1, path);
      break;
    }
    case SYS_openat:
      err = resolve(pid, (int)a[0], a[1], 1, path);
      break;
    default: /* open, creat, truncate */
      err = resolve(pid, AT_FDCWD, a[0], 1, path);
  }
  return err ? err : before_overwrite(path, COPY);
}

__attribute__((noreturn)) static void supervise(int fd, pid_t main_child, int status_pipe) {
  struct seccomp_notif_sizes sz;
  if (syscall(SYS_seccomp, SECCOMP_GET_NOTIF_SIZES, 0, &sz)) _exit(1);
  size_t qn = sz.seccomp_notif > sizeof(struct seccomp_notif) ? sz.seccomp_notif : sizeof(struct seccomp_notif);
  size_t rn = sz.seccomp_notif_resp > sizeof(struct seccomp_notif_resp) ? sz.seccomp_notif_resp
                                                                       : sizeof(struct seccomp_notif_resp);
  struct seccomp_notif *q = malloc(qn);
  struct seccomp_notif_resp *r = malloc(rn);
  if (!q || !r) _exit(1);

  for (;;) {
    int st;
    pid_t p;
    while ((p = waitpid(-1, &st, WNOHANG)) > 0)
      if (p == main_child) {
        if (write(status_pipe, &st, sizeof st) < 0) { /* the starter has gone */ }
        close(status_pipe);
      }
    struct pollfd pf = {.fd = fd, .events = POLLIN};
    int n = poll(&pf, 1, 25);
    if (n < 0 && errno != EINTR) _exit(1);
    if (n <= 0) continue;
    if (pf.revents & POLLIN) {
      memset(q, 0, qn);
      if (ioctl(fd, SECCOMP_IOCTL_NOTIF_RECV, q)) continue;
      int done = 0;
      int err = decide(fd, q, &done);
      memset(r, 0, rn);
      r->id = q->id;
      if (err) r->error = -err;
      else if (!done) r->flags = SECCOMP_USER_NOTIF_FLAG_CONTINUE;
      ioctl(fd, SECCOMP_IOCTL_NOTIF_SEND, r);
    } else if (pf.revents & (POLLHUP | POLLERR)) {
      /* Every guarded process has exited. Collect the main one if that is still due. */
      while ((p = waitpid(-1, &st, 0)) > 0)
        if (p == main_child && write(status_pipe, &st, sizeof st) < 0) { /* starter gone */ }
      _exit(0);
    }
  }
}

int snowy_guard_main(int argc, char **argv) {
  if (argc < 2) {
    fprintf(stderr, "usage: snowy guard COMMAND [ARGS...]\n");
    return 2;
  }
  const char *home = getenv("HOME"), *data = getenv("XDG_DATA_HOME");
  if (!home || home[0] != '/') {
    fprintf(stderr, "snowy-guard: HOME is not set\n");
    return 126;
  }
  char dir[PATH_MAX - 16];
  if (data && data[0] == '/') snprintf(dir, sizeof dir, "%s", data);
  else snprintf(dir, sizeof dir, "%s/.local/share", home);
  mkdirs(dir);
  char real[PATH_MAX];
  if (!realpath(dir, real) || strlen(real) > sizeof home_trash - 16) return 126;
  snprintf(home_trash, sizeof home_trash, "%.*s/Trash", (int)(sizeof home_trash - 16), real);

  struct stat ns;
  if (stat("/proc/self/ns/mnt", &ns)) return 126;
  own_mnt_ns = ns.st_ino;

  int status[2];
  if (pipe2(status, O_CLOEXEC)) return 126;
  pid_t sup = fork();
  if (sup < 0) return 126;
  if (sup > 0) {
    close(status[1]);
    int st;
    ssize_t n;
    while ((n = read(status[0], &st, sizeof st)) < 0 && errno == EINTR) {}
    if (n != sizeof st) {
      fprintf(stderr, "snowy-guard: could not start the guard, so the command was not run\n");
      return 126;
    }
    return WIFEXITED(st) ? WEXITSTATUS(st) : 128 + WTERMSIG(st);
  }

  /* Supervisor. As a subreaper it stays an ancestor of everything the command starts, which it
   * must be in order to read their memory. */
  close(status[0]);
  prctl(PR_SET_CHILD_SUBREAPER, 1);
  int sock[2];
  if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sock)) _exit(1);

  /* File times come from a clock that lags by up to a tick; wait so new files sort after this. */
  clock_gettime(CLOCK_REALTIME, &started);
  usleep(12000);

  pid_t child = fork();
  if (child < 0) _exit(1);
  if (child == 0) {
    close(sock[0]);
    int fd = install_filter();
    if (fd < 0 || send_fd(sock[1], fd)) _exit(126);
    close(fd);
    close(sock[1]);
    execvp(argv[1], argv + 1);
    fprintf(stderr, "snowy-guard: %s: %s\n", argv[1], strerror(errno));
    _exit(127);
  }
  close(sock[1]);
  int fd = recv_fd(sock[0]);
  if (fd < 0) {
    kill(child, SIGKILL);
    _exit(1);
  }
  /* Let go of the terminal or pipes so readers see the end of output when the command exits. */
  int null = open("/dev/null", O_RDWR);
  dup2(null, 0);
  dup2(null, 1);
  dup2(null, 2);
  signal(SIGINT, SIG_IGN);
  signal(SIGHUP, SIG_IGN);
  signal(SIGPIPE, SIG_IGN);
  supervise(fd, child, status[1]);
}
