/* What ordinary Linux programs expect of the system, one check per behaviour. The same binary runs on a real Linux (where
 * every check must pass) and on LoOS: a difference is a gap in the Linux layer.
 *   conform            all checks          conform <name>...   only these          conform bench       speed
 * Every check runs in a process of its own with a time limit, so one that hangs or crashes fails alone. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/audit.h>
#include <linux/capability.h>
#include <linux/filter.h>
#include <linux/futex.h>
#include <linux/seccomp.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <pty.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/file.h>
#include <sys/inotify.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/sem.h>
#include <sys/sendfile.h>
#include <sys/shm.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/timerfd.h>
#include <sys/times.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>
#include <utime.h>

extern char **environ;
static char dir[64];
#define CHECK(c) do { if (!(c)) { printf("    line %d: %s (errno %d %s)\n", __LINE__, #c, errno, strerror(errno)); fflush(stdout); _exit(1); } } while (0)
static const char *at(const char *n) { static char b[4][128]; static int i; i = (i + 1) & 3; snprintf(b[i], 128, "%s/%s", dir, n); return b[i]; }
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }
static void ms(int n) { struct timespec t = { n / 1000, n % 1000 * 1000000L }; nanosleep(&t, 0); }
static int slurp(const char *p, char *b, int n) { int f = open(p, O_RDONLY); if (f < 0) return -1; int r = 0, k; while (r < n - 1 && (k = read(f, b + r, n - 1 - r)) > 0) r += k; b[r] = 0; close(f); return r; }
static int put(const char *p, const char *s) { int f = open(p, O_WRONLY | O_CREAT | O_TRUNC, 0644); if (f < 0) return -1; int r = write(f, s, strlen(s)); close(f); return r; }
static long futex(int *u, int op, int v, struct timespec *t) { return syscall(SYS_futex, u, op, v, t, 0, 0); }

/* ---- processes and signals */
static void t_wait_status(void) { int s; pid_t p = fork(); if (!p) _exit(42); CHECK(waitpid(p, &s, 0) == p && WIFEXITED(s) && WEXITSTATUS(s) == 42);
    p = fork(); if (!p) { signal(SIGTERM, SIG_DFL); raise(SIGTERM); _exit(0); } CHECK(waitpid(p, &s, 0) == p && WIFSIGNALED(s) && WTERMSIG(s) == SIGTERM);
    errno = 0; CHECK(waitpid(-1, &s, 0) == -1 && errno == ECHILD); }
static void t_waitid_nowait(void) { siginfo_t i; pid_t p = fork(); if (!p) _exit(7); memset(&i, 0, sizeof i);
    CHECK(waitid(P_PID, p, &i, WEXITED | WNOWAIT) == 0 && i.si_pid == p && i.si_status == 7 && i.si_code == CLD_EXITED); int s; CHECK(waitpid(p, &s, 0) == p); }
static volatile siginfo_t got; static volatile int hits;
static void on_info(int s, siginfo_t *i, void *c) { (void)s; (void)c; *(siginfo_t *)&got = *i; hits++; }
static void handle(int s, int fl) { struct sigaction a = { .sa_sigaction = on_info, .sa_flags = SA_SIGINFO | fl }; sigemptyset(&a.sa_mask); sigaction(s, &a, 0); }
static void t_sigchld_info(void) { handle(SIGCHLD, 0); pid_t p = fork(); if (!p) _exit(9); while (!hits) ms(5); CHECK(got.si_signo == SIGCHLD && got.si_pid == p && got.si_status == 9 && got.si_code == CLD_EXITED); }
static void t_kill_info(void) { handle(SIGUSR1, 0); CHECK(kill(getpid(), SIGUSR1) == 0 && hits == 1 && got.si_code == SI_USER && got.si_pid == getpid() && got.si_uid == getuid()); }
static void t_sigqueue(void) { handle(SIGRTMIN, 0); union sigval v = { .sival_int = 77 }; sigset_t m, o; sigemptyset(&m); sigaddset(&m, SIGRTMIN); sigprocmask(SIG_BLOCK, &m, &o);
    for (int i = 0; i < 3; i++) CHECK(sigqueue(getpid(), SIGRTMIN, v) == 0); sigprocmask(SIG_SETMASK, &o, 0); CHECK(hits == 3 && got.si_code == SI_QUEUE && got.si_value.sival_int == 77); }
static void t_sa_restart(void) { int p[2]; char c; CHECK(!pipe(p)); handle(SIGALRM, SA_RESTART); pid_t k = fork(); if (!k) { ms(150); (void)!write(p[1], "x", 1); _exit(0); }
    struct itimerval it = { { 0, 0 }, { 0, 50000 } }; setitimer(ITIMER_REAL, &it, 0); CHECK(read(p[0], &c, 1) == 1 && hits == 1); }
static void t_eintr(void) { int p[2]; char c; CHECK(!pipe(p)); handle(SIGALRM, 0); struct itimerval it = { { 0, 0 }, { 0, 50000 } }; setitimer(ITIMER_REAL, &it, 0); CHECK(read(p[0], &c, 1) == -1 && errno == EINTR && hits == 1); }
static void t_alarm(void) { handle(SIGALRM, 0); CHECK(alarm(1) == 0); double t = now(); pause(); t = now() - t; CHECK(hits == 1 && t > 0.9 && t < 1.5); }
static void t_itimer_periodic(void) { handle(SIGALRM, 0); struct itimerval it = { { 0, 20000 }, { 0, 20000 } }; CHECK(!setitimer(ITIMER_REAL, &it, 0)); double t = now(); while (hits < 5) pause(); t = now() - t; CHECK(t > 0.08 && t < 0.4); }
static void t_posix_timer(void) { handle(SIGUSR2, 0); timer_t t; struct sigevent e = { .sigev_notify = SIGEV_SIGNAL, .sigev_signo = SIGUSR2 }; CHECK(!timer_create(CLOCK_MONOTONIC, &e, &t));
    struct itimerspec s = { { 0, 0 }, { 0, 30000000 } }; CHECK(!timer_settime(t, 0, &s, 0)); while (!hits) pause(); CHECK(got.si_code == SI_TIMER); CHECK(!timer_delete(t)); }
static void t_sigtimedwait(void) { sigset_t m; sigemptyset(&m); sigaddset(&m, SIGUSR1); sigprocmask(SIG_BLOCK, &m, 0); struct timespec z = { 0, 20000000 }; siginfo_t i; CHECK(sigtimedwait(&m, &i, &z) == -1 && errno == EAGAIN);
    kill(getpid(), SIGUSR1); CHECK(sigtimedwait(&m, &i, &z) == SIGUSR1 && i.si_pid == getpid()); }
static void t_sigsuspend(void) { sigset_t m, o; sigemptyset(&m); sigaddset(&m, SIGUSR1); sigprocmask(SIG_BLOCK, &m, &o); handle(SIGUSR1, 0); pid_t p = fork(); if (!p) { ms(30); kill(getppid(), SIGUSR1); _exit(0); } CHECK(sigsuspend(&o) == -1 && errno == EINTR && hits == 1); }
static void t_stop_cont(void) { int s; pid_t p = fork(); if (!p) for (;;) ms(10); CHECK(!kill(p, SIGSTOP)); CHECK(waitpid(p, &s, WUNTRACED) == p && WIFSTOPPED(s) && WSTOPSIG(s) == SIGSTOP);
    CHECK(!kill(p, SIGCONT)); CHECK(waitpid(p, &s, WCONTINUED) == p && WIFCONTINUED(s)); kill(p, SIGKILL); CHECK(waitpid(p, &s, 0) == p && WTERMSIG(s) == SIGKILL); }
static void t_process_group(void) { int p[2], s; CHECK(!pipe(p)); pid_t c = fork(); if (!c) { setpgid(0, 0); (void)!write(p[1], "r", 1); pause(); _exit(0); } char b; CHECK(read(p[0], &b, 1) == 1 && getpgid(c) == c); CHECK(!kill(-c, SIGTERM)); CHECK(waitpid(c, &s, 0) == c && WTERMSIG(s) == SIGTERM); }
static void t_setsid(void) { int s; pid_t c = fork(); if (!c) { pid_t r = setsid(); _exit(!(r == getpid() && getsid(0) == r && getpgrp() == r)); } CHECK(waitpid(c, &s, 0) == c && s == 0); }
static void fault_exit(int s, siginfo_t *i, void *u) { (void)s; ucontext_t *c = u; _exit(!(i->si_addr == (void *)0x1234 && i->si_code == SEGV_MAPERR && c->uc_mcontext.gregs[REG_RIP])); }
static void t_fault_info(void) { int s; pid_t c = fork(); if (!c) { struct sigaction a = { .sa_sigaction = on_info, .sa_flags = SA_SIGINFO }; a.sa_sigaction = fault_exit; sigaction(SIGSEGV, &a, 0); *(volatile int *)0x1234 = 1; _exit(2); } CHECK(waitpid(c, &s, 0) == c && WIFEXITED(s) && WEXITSTATUS(s) == 0); }
static void t_pdeathsig(void) { int p[2]; char b; CHECK(!pipe(p)); pid_t c = fork(); if (!c) { if (!fork()) { prctl(PR_SET_PDEATHSIG, SIGKILL); (void)!write(p[1], "r", 1); pause(); } ms(60); _exit(0); } close(p[1]); CHECK(read(p[0], &b, 1) == 1); CHECK(read(p[0], &b, 1) == 0); }
static void t_spawn(void) { pid_t c; int s; char *a[] = { "conform", "exit3", 0 }; CHECK(!posix_spawn(&c, "/proc/self/exe", 0, 0, a, environ)); CHECK(waitpid(c, &s, 0) == c && WEXITSTATUS(s) == 3); }
static void t_popen(void) { FILE *f = popen("echo one; echo two | cat; exit 5", "r"); CHECK(f); char b[64] = ""; size_t n = fread(b, 1, 63, f); b[n] = 0; CHECK(!strcmp(b, "one\ntwo\n")); CHECK(WEXITSTATUS(pclose(f)) == 5); }
static void t_pidfd(void) { pid_t c = fork(); if (!c) { ms(40); _exit(0); } int f = syscall(SYS_pidfd_open, c, 0); CHECK(f >= 0); struct pollfd q = { f, POLLIN, 0 }; CHECK(poll(&q, 1, 0) == 0); CHECK(poll(&q, 1, 2000) == 1 && q.revents & POLLIN); siginfo_t i; CHECK(!waitid(P_PIDFD, f, &i, WEXITED)); }
static void t_subreaper(void) { int p[2]; pid_t g; CHECK(!prctl(PR_SET_CHILD_SUBREAPER, 1)); CHECK(!pipe(p)); pid_t c = fork(); if (!c) { g = fork(); if (!g) { ms(50); _exit(4); } (void)!write(p[1], &g, sizeof g); _exit(0); } CHECK(read(p[0], &g, sizeof g) == sizeof g); int s; CHECK(waitpid(c, &s, 0) == c); CHECK(waitpid(g, &s, 0) == g && WEXITSTATUS(s) == 4); }
/* ---- threads */
static pthread_mutex_t mx = PTHREAD_MUTEX_INITIALIZER; static pthread_cond_t cv = PTHREAD_COND_INITIALIZER; static long total; static int turn;
static void *adder(void *a) { for (int i = 0; i < 20000; i++) { pthread_mutex_lock(&mx); total++; pthread_mutex_unlock(&mx); } return a; }
static void t_threads(void) { pthread_t t[8]; void *r; for (long i = 0; i < 8; i++) CHECK(!pthread_create(&t[i], 0, adder, (void *)i)); for (long i = 0; i < 8; i++) CHECK(!pthread_join(t[i], &r) && r == (void *)i); CHECK(total == 160000); }
static void t_cond_timeout(void) { struct timespec t; clock_gettime(CLOCK_REALTIME, &t); t.tv_nsec += 50000000; if (t.tv_nsec >= 1000000000) t.tv_sec++, t.tv_nsec -= 1000000000; pthread_mutex_lock(&mx); double a = now(); CHECK(pthread_cond_timedwait(&cv, &mx, &t) == ETIMEDOUT); a = now() - a; CHECK(a > 0.04 && a < 0.3); }
static void *canceled(void *a) { for (;;) pause(); return a; }
static void t_cancel(void) { pthread_t t; void *r; CHECK(!pthread_create(&t, 0, canceled, 0)); ms(20); CHECK(!pthread_cancel(t) && !pthread_join(t, &r) && r == PTHREAD_CANCELED); }
static void t_shared_futex(void) { int *w = mmap(0, 4096, 3, MAP_SHARED | MAP_ANONYMOUS, -1, 0); pid_t c = fork(); if (!c) { while (!__atomic_load_n(w, 5)) futex(w, FUTEX_WAIT, 0, 0); _exit(0); } ms(40); __atomic_store_n(w, 1, 5); CHECK(futex(w, FUTEX_WAKE, 1, 0) == 1); int s; CHECK(waitpid(c, &s, 0) == c && !s); }
static void t_shared_mutex(void) { struct { pthread_mutex_t m; long n; } *s = mmap(0, 4096, 3, MAP_SHARED | MAP_ANONYMOUS, -1, 0); pthread_mutexattr_t a; pthread_mutexattr_init(&a); pthread_mutexattr_setpshared(&a, 1); pthread_mutex_init(&s->m, &a);
    for (int k = 0; k < 4; k++) if (!fork()) { for (int i = 0; i < 5000; i++) { pthread_mutex_lock(&s->m); s->n++; pthread_mutex_unlock(&s->m); } _exit(0); } int st; while (wait(&st) > 0) CHECK(!st); CHECK(s->n == 20000); }
static void t_robust_mutex(void) { pthread_mutex_t *m = mmap(0, 4096, 3, MAP_SHARED | MAP_ANONYMOUS, -1, 0); pthread_mutexattr_t a; pthread_mutexattr_init(&a); pthread_mutexattr_setpshared(&a, 1); pthread_mutexattr_setrobust(&a, PTHREAD_MUTEX_ROBUST); pthread_mutex_init(m, &a); if (!fork()) { pthread_mutex_lock(m); _exit(0); } wait(0); CHECK(pthread_mutex_lock(m) == EOWNERDEAD); }
static void t_pi_mutex(void) { pthread_mutexattr_t a; pthread_mutexattr_init(&a); CHECK(!pthread_mutexattr_setprotocol(&a, PTHREAD_PRIO_INHERIT)); CHECK(!pthread_mutex_init(&mx, &a)); pthread_t t[4]; total = 0; for (long i = 0; i < 4; i++) CHECK(!pthread_create(&t[i], 0, adder, 0)); for (int i = 0; i < 4; i++) pthread_join(t[i], 0); CHECK(total == 80000); }
static void t_named_sem(void) { sem_unlink("/conf"); sem_t *s = sem_open("/conf", O_CREAT, 0600, 0); CHECK(s != SEM_FAILED); if (!fork()) { sem_t *c = sem_open("/conf", 0); ms(20); sem_post(c); _exit(0); } CHECK(!sem_wait(s)); sem_unlink("/conf"); }
static void *spin_unmap(void *a) { volatile char **p = a; while (__atomic_load_n(&turn, 5) < 2) if (*p) (void)**p; return 0; }
static void t_unmap_other_cpu(void) { /* a page another thread keeps reading must fault or show the new mapping, never the old page */
    static char *volatile page; pthread_t t; CHECK(!pthread_create(&t, 0, spin_unmap, (void *)&page)); page = mmap(0, 4096, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); page[0] = 1; for (int i = 0; i < 300; i++) { char *n = mmap(page, 4096, 3, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0); CHECK(n == page && n[0] == 0); n[0] = i; } turn = 2; pthread_join(t, 0); }
static char *cowp; static void *cow_reader(void *a) { while (!__atomic_load_n(&turn, 5)) sched_yield(); long bad = 0; for (int i = 0; i < 64; i++) bad += cowp[i * 4096] != 2; (void)a; return (void *)bad; }
static void t_cow_threads(void) { cowp = mmap(0, 64 * 4096, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); memset(cowp, 1, 64 * 4096); pthread_t t; CHECK(!pthread_create(&t, 0, cow_reader, 0)); pid_t c = fork(); if (!c) { ms(40); _exit(cowp[0] != 1); } memset(cowp, 2, 64 * 4096); __atomic_store_n(&turn, 1, 5); void *r; pthread_join(t, &r); CHECK(!r); int s; CHECK(waitpid(c, &s, 0) == c && !s); }
/* ---- files */
static void t_file_basic(void) { char b[32]; int f = open(at("f"), O_RDWR | O_CREAT | O_TRUNC, 0640); CHECK(f >= 0 && write(f, "hello world", 11) == 11 && lseek(f, 6, SEEK_SET) == 6 && read(f, b, 5) == 5 && !memcmp(b, "world", 5)); CHECK(pwrite(f, "J", 1, 0) == 1 && pread(f, b, 5, 0) == 5 && !memcmp(b, "Jello", 5)); struct stat s; CHECK(!fstat(f, &s) && s.st_size == 11 && S_ISREG(s.st_mode) && (s.st_mode & 0777) == 0640 && s.st_uid == getuid() && s.st_nlink == 1); CHECK(!ftruncate(f, 5) && !fstat(f, &s) && s.st_size == 5); errno = 0; CHECK(open(at("f"), O_CREAT | O_EXCL, 0600) == -1 && errno == EEXIST); }
static void t_append(void) { int a = open(at("ap"), O_WRONLY | O_CREAT | O_APPEND, 0600), b = open(at("ap"), O_WRONLY | O_APPEND); CHECK(a >= 0 && b >= 0); (void)!write(a, "a", 1); (void)!write(b, "b", 1); (void)!write(a, "c", 1); char t[8]; CHECK(slurp(at("ap"), t, 8) == 3 && !strcmp(t, "abc")); }
static void t_dirs(void) { CHECK(!mkdir(at("d"), 0755) && put(at("d/x"), "1") == 1 && put(at("d/y"), "2") == 1); errno = 0; CHECK(rmdir(at("d")) == -1 && errno == ENOTEMPTY); DIR *d = opendir(at("d")); int n = 0; struct dirent *e; while ((e = readdir(d))) n += e->d_name[0] != '.' && e->d_type == DT_REG; closedir(d); CHECK(n == 2); CHECK(!rename(at("d/x"), at("d/z")) && access(at("d/x"), F_OK) == -1 && errno == ENOENT); CHECK(!unlink(at("d/z")) && !unlink(at("d/y")) && !rmdir(at("d"))); }
static void t_links(void) { char b[64]; put(at("l"), "data"); CHECK(!symlink("l", at("s")) && readlink(at("s"), b, 64) == 1 && b[0] == 'l'); struct stat s; CHECK(!lstat(at("s"), &s) && S_ISLNK(s.st_mode)); CHECK(!link(at("l"), at("h")) && !stat(at("h"), &s) && s.st_nlink == 2); struct stat q; CHECK(!stat(at("l"), &q) && q.st_ino == s.st_ino); unlink(at("l")); CHECK(slurp(at("h"), b, 64) == 4); }
static void t_mode_time(void) { struct stat s; put(at("m"), "x"); CHECK(!chmod(at("m"), 0751) && !stat(at("m"), &s) && (s.st_mode & 07777) == 0751); struct timespec t[2] = { { 1000000000, 5 }, { 1100000000, 0 } }; CHECK(!utimensat(AT_FDCWD, at("m"), t, 0) && !stat(at("m"), &s) && s.st_mtime == 1100000000); umask(077); close(open(at("u"), O_CREAT | O_WRONLY, 0666)); CHECK(!stat(at("u"), &s) && (s.st_mode & 0777) == 0600); }
static void t_unlinked_open(void) { int f = open(at("g"), O_RDWR | O_CREAT, 0600); CHECK(write(f, "abc", 3) == 3 && !unlink(at("g"))); char b[4]; CHECK(pread(f, b, 3, 0) == 3); struct stat s; CHECK(!fstat(f, &s) && s.st_nlink == 0); }
static void t_tmpfile_named(void) { int f = open(dir, O_TMPFILE | O_RDWR, 0644); CHECK(f >= 0 && write(f, "abc", 3) == 3); char l[64]; snprintf(l, 64, "/proc/self/fd/%d", f); CHECK(!linkat(AT_FDCWD, l, AT_FDCWD, at("named"), AT_SYMLINK_FOLLOW)); struct stat s; CHECK(!stat(at("named"), &s) && s.st_size == 3 && s.st_nlink == 1); CHECK(write(f, "de", 2) == 2); close(f); CHECK(!stat(at("named"), &s) && s.st_size == 5); int g = open(dir, O_TMPFILE | O_RDWR, 0644); snprintf(l, 64, "/proc/self/fd/%d", g); CHECK(linkat(AT_FDCWD, l, AT_FDCWD, at("named"), AT_SYMLINK_FOLLOW) == -1 && errno == EEXIST); }
static void t_sparse(void) { int f = memfd_create("s", 0); CHECK(f >= 0 && !ftruncate(f, 1L << 34)); char *p = mmap(0, 1L << 34, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_NORESERVE, f, 0); CHECK(p != MAP_FAILED); p[(1L << 33) + 5] = 7; CHECK(p[1L << 33] == 0 && p[(1L << 34) - 1] == 0); char c = 1; CHECK(pread(f, &c, 1, (1L << 33) + 5) == 1 && c == 7); CHECK(pwrite(f, "z", 1, (1L << 34) - 1) == 1 && p[(1L << 34) - 1] == 'z'); munmap(p, 1L << 34); CHECK(pread(f, &c, 1, (1L << 33) + 5) == 1 && c == 7); }
static int open2(int d, const char *n, unsigned long fl, unsigned long how) { unsigned long h[3] = { fl, 0, how }; return syscall(SYS_openat2, d, n, h, sizeof h); }
static void t_openat2(void) { mkdir(at("b"), 0755); mkdir(at("b/c"), 0755); close(open(at("b/c/f"), O_CREAT | O_WRONLY, 0644)); (void)!symlink("c/f", at("b/in")); (void)!symlink("/c/f", at("b/abs")); (void)!symlink("../..", at("b/c/up")); int d = open(at("b"), O_PATH | O_DIRECTORY); CHECK(d >= 0); CHECK(open2(d, "in", O_RDONLY, 8) >= 0 && open2(d, "c/../c/f", O_RDONLY, 8) >= 0); CHECK(open2(d, "abs", O_RDONLY, 8) == -1 && errno == EXDEV); CHECK(open2(d, "../b/c/f", O_RDONLY, 8) == -1 && errno == EXDEV); CHECK(open2(d, "abs", O_RDONLY, 16) >= 0 && open2(d, "/../../c/f", O_RDONLY, 16) >= 0 && open2(d, "c/up/c/f", O_RDONLY, 16) >= 0); CHECK(open2(d, "in", O_RDONLY, 4) == -1 && errno == ELOOP); CHECK(open2(d, "c/f", O_RDONLY, 4) >= 0); CHECK(open2(d, "nope", O_RDONLY, 8) == -1 && errno == ENOENT); }
static void t_opath(void) { int d = open("/", O_PATH), n = open("/dev/null", O_PATH), t = open("/dev/tty", O_PATH); CHECK(d >= 0 && n >= 0 && t >= 0); struct stat s; CHECK(!fstat(n, &s) && S_ISCHR(s.st_mode)); CHECK(write(n, "x", 1) == -1 && errno == EBADF); char l[64], b[64]; snprintf(l, 64, "/proc/self/fd/%d/dev/null", d); CHECK(!stat(l, &s) && S_ISCHR(s.st_mode)); CHECK(readlink("/sys/class", b, 64) == -1 && errno == EINVAL); CHECK(realpath("/sys/class", 0)); }
static void t_flock(void) { int a = open(at("k"), O_RDWR | O_CREAT, 0600), b = open(at("k"), O_RDWR); CHECK(!flock(a, LOCK_EX)); errno = 0; CHECK(flock(b, LOCK_EX | LOCK_NB) == -1 && errno == EWOULDBLOCK); flock(a, LOCK_UN); CHECK(!flock(b, LOCK_EX | LOCK_NB)); }
static void t_fcntl_lock(void) { int a = open(at("k2"), O_RDWR | O_CREAT, 0600); struct flock l = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 10 }; CHECK(!fcntl(a, F_SETLK, &l)); int s; pid_t c = fork(); if (!c) { struct flock q = l; int r = fcntl(a, F_SETLK, &q) == -1 && (errno == EAGAIN || errno == EACCES); q = l; r &= !fcntl(a, F_GETLK, &q) && q.l_type == F_WRLCK && q.l_pid == getppid(); q.l_type = F_WRLCK; q.l_whence = 0; q.l_start = 20; q.l_len = 5; r &= !fcntl(a, F_SETLK, &q); _exit(!r); } CHECK(waitpid(c, &s, 0) == c && !s); }
static void t_mmap_file(void) { int f = open(at("mm"), O_RDWR | O_CREAT, 0600); CHECK(!ftruncate(f, 8192)); char *p = mmap(0, 8192, 3, MAP_SHARED, f, 0); CHECK(p != MAP_FAILED); strcpy(p + 4096, "mapped"); char b[8]; CHECK(pread(f, b, 7, 4096) == 7 && !strcmp(b, "mapped")); CHECK(pwrite(f, "W", 1, 0) == 1 && p[0] == 'W'); pid_t c = fork(); if (!c) { p[1] = 'c'; _exit(0); } wait(0); CHECK(p[1] == 'c'); char *q = mmap(0, 8192, 3, MAP_PRIVATE, f, 0); q[0] = 'p'; CHECK(p[0] == 'W'); }
static void t_mmap_sigbus(void) { int f = open(at("sb"), O_RDWR | O_CREAT, 0600); CHECK(!ftruncate(f, 100)); char *p = mmap(0, 8192, 1, MAP_SHARED, f, 0); int s; pid_t c = fork(); if (!c) { (void)*(volatile char *)(p + 4096); _exit(0); } CHECK(waitpid(c, &s, 0) == c && WIFSIGNALED(s) && WTERMSIG(s) == SIGBUS); }
static void t_mremap(void) { char *p = mmap(0, 8192, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); strcpy(p, "keep"); p = mremap(p, 8192, 1 << 20, MREMAP_MAYMOVE); CHECK(p != MAP_FAILED && !strcmp(p, "keep")); p[(1 << 20) - 1] = 1; CHECK(!munmap(p, 1 << 20)); }
static void t_sendfile_splice(void) { put(at("sf"), "0123456789"); int f = open(at("sf"), O_RDONLY), p[2]; char b[16]; CHECK(!pipe(p)); off_t o = 2; CHECK(sendfile(p[1], f, &o, 4) == 4 && o == 6 && read(p[0], b, 16) == 4 && !memcmp(b, "2345", 4)); loff_t lo = 0; CHECK(splice(f, &lo, p[1], 0, 5, 0) == 5 && read(p[0], b, 16) == 5); }
static void t_inotify(void) { int n = inotify_init1(IN_NONBLOCK); CHECK(n >= 0); int w = inotify_add_watch(n, dir, IN_CREATE | IN_DELETE | IN_CLOSE_WRITE | IN_MOVED_TO); CHECK(w >= 0); put(at("in"), "x"); struct pollfd q = { n, POLLIN, 0 }; CHECK(poll(&q, 1, 1000) == 1); char b[4096] __attribute__((aligned(8))); int r = read(n, b, 4096), cr = 0, cl = 0; for (int i = 0; i < r;) { struct inotify_event *e = (void *)(b + i); if (e->len && !strcmp(e->name, "in")) { cr |= !!(e->mask & IN_CREATE); cl |= !!(e->mask & IN_CLOSE_WRITE); } i += sizeof *e + e->len; } CHECK(cr && cl); }
static void t_fifo(void) { CHECK(!mkfifo(at("ff"), 0600)); if (!fork()) { int f = open(at("ff"), O_WRONLY); (void)!write(f, "hi", 2); _exit(0); } char b[4]; int f = open(at("ff"), O_RDONLY); CHECK(f >= 0 && read(f, b, 4) == 2 && read(f, b, 4) == 0); struct stat s; CHECK(!stat(at("ff"), &s) && S_ISFIFO(s.st_mode)); }
static void t_statvfs(void) { struct statvfs s; CHECK(!statvfs(dir, &s) && s.f_bsize && s.f_blocks && s.f_bavail && s.f_namemax >= 143); }
static void t_fallocate_seek(void) { int f = open(at("fa"), O_RDWR | O_CREAT, 0600); CHECK(!posix_fallocate(f, 0, 10000)); struct stat s; CHECK(!fstat(f, &s) && s.st_size == 10000); CHECK(lseek(f, 0, SEEK_HOLE) >= 0); }
static void t_openat_rel(void) { CHECK(!mkdir(at("o"), 0755)); int d = open(at("o"), O_RDONLY | O_DIRECTORY); int f = openat(d, "in", O_CREAT | O_RDWR, 0600); CHECK(f >= 0 && !faccessat(d, "in", F_OK, 0) && !renameat(d, "in", d, "out") && !unlinkat(d, "out", 0)); CHECK(!fchdir(d)); char b[128]; CHECK(getcwd(b, 128) && strstr(b, "/o")); }
static void t_rename_noreplace(void) { put(at("ra"), "a"); put(at("rb"), "b"); CHECK(renameat2(AT_FDCWD, at("ra"), AT_FDCWD, at("rb"), RENAME_NOREPLACE) == -1 && errno == EEXIST); CHECK(!renameat2(AT_FDCWD, at("ra"), AT_FDCWD, at("rb"), RENAME_EXCHANGE)); char b[4]; CHECK(slurp(at("ra"), b, 4) == 1 && b[0] == 'b'); }
static void t_tmpfile(void) { int f = open(dir, O_TMPFILE | O_RDWR, 0600); CHECK(f >= 0 && write(f, "x", 1) == 1); FILE *t = tmpfile(); CHECK(t && fputs("y", t) >= 0); }
/* ---- pipes, sockets, events */
static void t_pipe(void) { int p[2]; char b[8]; CHECK(!pipe2(p, O_NONBLOCK | O_CLOEXEC)); CHECK(read(p[0], b, 8) == -1 && errno == EAGAIN); int n = 0; while (write(p[1], dir, 64) == 64) n += 64; CHECK(errno == EAGAIN && n == 65536); signal(SIGPIPE, SIG_IGN); close(p[0]); CHECK(write(p[1], "x", 1) == -1 && errno == EPIPE); CHECK(fcntl(p[1], F_GETFD) == FD_CLOEXEC); }
static void t_sigpipe(void) { int s; pid_t c = fork(); if (!c) { int p[2]; signal(SIGPIPE, SIG_DFL); (void)!pipe(p); close(p[0]); (void)!write(p[1], "x", 1); _exit(0); } CHECK(waitpid(c, &s, 0) == c && WIFSIGNALED(s) && WTERMSIG(s) == SIGPIPE); }
static void t_unix_sock(void) { struct sockaddr_un a = { AF_UNIX, "" }; strcpy(a.sun_path, at("sock")); int l = socket(AF_UNIX, SOCK_STREAM, 0); CHECK(!bind(l, (void *)&a, sizeof a) && !listen(l, 5)); int c = socket(AF_UNIX, SOCK_STREAM, 0); CHECK(!connect(c, (void *)&a, sizeof a)); int s = accept(l, 0, 0); CHECK(s >= 0); struct ucred u; socklen_t n = sizeof u; CHECK(!getsockopt(s, SOL_SOCKET, SO_PEERCRED, &u, &n) && u.pid == getpid() && u.uid == getuid()); char b[4]; CHECK(send(c, "hey", 3, 0) == 3 && recv(s, b, 4, MSG_PEEK) == 3 && recv(s, b, 4, 0) == 3); shutdown(c, SHUT_WR); CHECK(recv(s, b, 4, 0) == 0 && send(s, "b", 1, 0) == 1 && recv(c, b, 4, 0) == 1); }
static void t_unix_abstract(void) { struct sockaddr_un a = { AF_UNIX, "\0conform-abs" }; socklen_t n = 2 + 12; int l = socket(AF_UNIX, SOCK_STREAM, 0); CHECK(!bind(l, (void *)&a, n) && !listen(l, 1)); int c = socket(AF_UNIX, SOCK_STREAM, 0); CHECK(!connect(c, (void *)&a, n)); }
static void t_unix_dgram(void) { int s[2]; char b[8]; CHECK(!socketpair(AF_UNIX, SOCK_DGRAM, 0, s)); CHECK(send(s[0], "ab", 2, 0) == 2 && send(s[0], "cde", 3, 0) == 3 && recv(s[1], b, 8, 0) == 2 && recv(s[1], b, 1, MSG_TRUNC) == 3); }
static void t_scm_rights(void) { int s[2], p[2]; CHECK(!socketpair(AF_UNIX, SOCK_STREAM, 0, s) && !pipe(p)); char c = 'x', cb[CMSG_SPACE(4)] = { 0 }; struct iovec v = { &c, 1 }; struct msghdr m = { .msg_iov = &v, .msg_iovlen = 1, .msg_control = cb, .msg_controllen = sizeof cb }; struct cmsghdr *h = CMSG_FIRSTHDR(&m); h->cmsg_level = SOL_SOCKET; h->cmsg_type = SCM_RIGHTS; h->cmsg_len = CMSG_LEN(4); memcpy(CMSG_DATA(h), &p[1], 4); CHECK(sendmsg(s[0], &m, 0) == 1); memset(cb, 0, sizeof cb); m.msg_controllen = sizeof cb; CHECK(recvmsg(s[1], &m, 0) == 1); int f; memcpy(&f, CMSG_DATA(CMSG_FIRSTHDR(&m)), 4); CHECK(write(f, "z", 1) == 1 && read(p[0], &c, 1) == 1 && c == 'z'); }
static void t_scm_credentials(void) { int s[2], one = 1; CHECK(!socketpair(AF_UNIX, SOCK_SEQPACKET, 0, s) && !setsockopt(s[0], SOL_SOCKET, SO_PASSCRED, &one, 4)); pid_t c = fork(); if (!c) { (void)!write(s[1], "hi", 2); _exit(0); } char b[8], cb[64] = { 0 }; struct iovec v = { b, 8 }; struct msghdr m = { .msg_iov = &v, .msg_iovlen = 1, .msg_control = cb, .msg_controllen = sizeof cb }; CHECK(recvmsg(s[0], &m, 0) == 2); struct cmsghdr *h = CMSG_FIRSTHDR(&m); CHECK(h && h->cmsg_type == SCM_CREDENTIALS); struct ucred *u = (void *)CMSG_DATA(h); CHECK(u->pid == c && u->uid == getuid() && u->gid == getgid()); }
static void t_tcp_loopback(void) { struct sockaddr_in a = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) }; socklen_t n = sizeof a; int one = 1, l = socket(AF_INET, SOCK_STREAM, 0); CHECK(!setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &one, 4) && !bind(l, (void *)&a, n) && !listen(l, 5) && !getsockname(l, (void *)&a, &n) && a.sin_port); int c = socket(AF_INET, SOCK_STREAM, 0); CHECK(!connect(c, (void *)&a, n)); CHECK(!setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one, 4)); struct sockaddr_in q; n = sizeof q; int s = accept(l, (void *)&q, &n); CHECK(s >= 0 && q.sin_addr.s_addr == htonl(INADDR_LOOPBACK)); pid_t k = fork(); if (!k) { char z[65536]; memset(z, 7, sizeof z); for (int i = 0; i < 16; i++) { char *p = z; int left = sizeof z; while (left > 0) { int r = send(c, p, left, 0); if (r <= 0) _exit(1); p += r; left -= r; } } _exit(0); } close(c); static char b[65536]; long t = 0; int r; while ((r = recv(s, b, sizeof b, 0)) > 0) t += r; CHECK(t == 1 << 20); }
static void t_udp_loopback(void) { struct sockaddr_in a = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) }; socklen_t n = sizeof a; int s = socket(AF_INET, SOCK_DGRAM, 0), c = socket(AF_INET, SOCK_DGRAM, 0); CHECK(!bind(s, (void *)&a, n) && !getsockname(s, (void *)&a, &n)); CHECK(sendto(c, "ping", 4, 0, (void *)&a, n) == 4); struct sockaddr_in f; char b[8]; n = sizeof f; struct pollfd q = { s, POLLIN, 0 }; CHECK(poll(&q, 1, 1000) == 1 && recvfrom(s, b, 8, 0, (void *)&f, &n) == 4 && sendto(s, "pong", 4, 0, (void *)&f, n) == 4 && recv(c, b, 8, 0) == 4); }
static void t_ipv6_loopback(void) { struct sockaddr_in6 a = { .sin6_family = AF_INET6, .sin6_addr = IN6ADDR_LOOPBACK_INIT }; socklen_t n = sizeof a; int l = socket(AF_INET6, SOCK_STREAM, 0); CHECK(l >= 0 && !bind(l, (void *)&a, n) && !listen(l, 1) && !getsockname(l, (void *)&a, &n)); int c = socket(AF_INET6, SOCK_STREAM, 0); CHECK(!connect(c, (void *)&a, n) && accept(l, 0, 0) >= 0); }
static void t_connect_refused(void) { struct sockaddr_in a = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) }; socklen_t n = sizeof a; int l = socket(AF_INET, SOCK_STREAM, 0); CHECK(!bind(l, (void *)&a, n) && !getsockname(l, (void *)&a, &n)); close(l); int c = socket(AF_INET, SOCK_STREAM, 0); CHECK(connect(c, (void *)&a, sizeof a) == -1 && errno == ECONNREFUSED); }
static void t_epoll(void) { int e = epoll_create1(0), p[2], v = eventfd(0, EFD_NONBLOCK); CHECK(e >= 0 && v >= 0 && !pipe(p)); struct epoll_event a = { EPOLLIN | EPOLLET, { .fd = p[0] } }, b = { EPOLLIN | EPOLLONESHOT, { .fd = v } }, o[4]; CHECK(!epoll_ctl(e, EPOLL_CTL_ADD, p[0], &a) && !epoll_ctl(e, EPOLL_CTL_ADD, v, &b)); CHECK(epoll_wait(e, o, 4, 20) == 0); (void)!write(p[1], "x", 1); CHECK(epoll_wait(e, o, 4, 100) == 1 && o[0].data.fd == p[0]); CHECK(epoll_wait(e, o, 4, 10) == 0); uint64_t one = 1; (void)!write(v, &one, 8); CHECK(epoll_wait(e, o, 4, 100) == 1); (void)!write(v, &one, 8); CHECK(epoll_wait(e, o, 4, 10) == 0); b.events = EPOLLIN; CHECK(!epoll_ctl(e, EPOLL_CTL_MOD, v, &b) && epoll_wait(e, o, 4, 100) == 1); }
static void *late_write(void *a) { ms(40); (void)!write((int)(long)a, "x", 1); return 0; }
static void t_epoll_wakeup(void) { int e = epoll_create1(0), p[2]; CHECK(!pipe(p)); struct epoll_event a = { EPOLLIN, { 0 } }, o; epoll_ctl(e, EPOLL_CTL_ADD, p[0], &a); pthread_t t; pthread_create(&t, 0, late_write, (void *)(long)p[1]); double s = now(); CHECK(epoll_wait(e, &o, 1, 2000) == 1); s = now() - s; CHECK(s > 0.03 && s < 0.2); }
static void t_signalfd(void) { sigset_t m; sigemptyset(&m); sigaddset(&m, SIGUSR1); sigprocmask(SIG_BLOCK, &m, 0); int f = signalfd(-1, &m, SFD_NONBLOCK); CHECK(f >= 0); struct signalfd_siginfo i; CHECK(read(f, &i, sizeof i) == -1 && errno == EAGAIN); kill(getpid(), SIGUSR1); struct pollfd q = { f, POLLIN, 0 }; CHECK(poll(&q, 1, 500) == 1 && read(f, &i, sizeof i) == sizeof i && i.ssi_signo == SIGUSR1 && (pid_t)i.ssi_pid == getpid()); }
static void t_timerfd(void) { int f = timerfd_create(CLOCK_MONOTONIC, 0); struct itimerspec s = { { 0, 10000000 }, { 0, 10000000 } }; double t = now(); CHECK(f >= 0 && !timerfd_settime(f, 0, &s, 0)); ms(55); uint64_t n; CHECK(read(f, &n, 8) == 8); t = (now() - t) * 100; CHECK(n >= 4 && n <= t + 1); }
static void t_select(void) { int p[2]; CHECK(!pipe(p)); fd_set r; FD_ZERO(&r); FD_SET(p[0], &r); struct timeval t = { 0, 30000 }; double a = now(); CHECK(select(p[0] + 1, &r, 0, 0, &t) == 0); a = now() - a; CHECK(a > 0.025 && a < 0.2); }
static void t_memfd(void) { int f = memfd_create("m", MFD_ALLOW_SEALING); CHECK(f >= 0 && !ftruncate(f, 4096) && !fcntl(f, F_ADD_SEALS, F_SEAL_SHRINK | F_SEAL_WRITE)); CHECK(write(f, "x", 1) == -1 && errno == EPERM && ftruncate(f, 0) == -1); }
/* ---- System V and POSIX IPC */
static void t_sysv_shm(void) { int i = shmget(IPC_PRIVATE, 4096, IPC_CREAT | 0600); CHECK(i >= 0); int *p = shmat(i, 0, 0); CHECK(p != (void *)-1); if (!fork()) { *p = 5; _exit(0); } wait(0); CHECK(*p == 5 && !shmctl(i, IPC_RMID, 0) && !shmdt(p)); }
static void t_sysv_sem(void) { int i = semget(IPC_PRIVATE, 1, IPC_CREAT | 0600); CHECK(i >= 0); if (!fork()) { ms(20); struct sembuf u = { 0, 1, 0 }; semop(i, &u, 1); _exit(0); } struct sembuf d = { 0, -1, 0 }; CHECK(!semop(i, &d, 1)); semctl(i, 0, IPC_RMID); }
static void t_posix_shm(void) { shm_unlink("/c"); int f = shm_open("/c", O_CREAT | O_RDWR, 0600); CHECK(f >= 0 && !ftruncate(f, 4096)); int *p = mmap(0, 4096, 3, MAP_SHARED, f, 0); if (!fork()) { int g = shm_open("/c", O_RDWR, 0); int *q = mmap(0, 4096, 3, MAP_SHARED, g, 0); *q = 9; _exit(0); } wait(0); CHECK(*p == 9); shm_unlink("/c"); }
/* ---- terminals */
static void t_pty(void) { int m, s; char n[64], b[64]; struct winsize w = { 30, 100, 0, 0 }; CHECK(!openpty(&m, &s, n, 0, &w)); CHECK(isatty(s) && !strncmp(n, "/dev/pts/", 9)); struct winsize q; CHECK(!ioctl(s, TIOCGWINSZ, &q) && q.ws_row == 30 && q.ws_col == 100); CHECK(write(m, "hi\n", 3) == 3 && read(s, b, 64) == 3 && read(m, b, 64) == 4 && !memcmp(b, "hi\r\n", 4)); struct termios t; CHECK(!tcgetattr(s, &t)); cfmakeraw(&t); CHECK(!tcsetattr(s, TCSANOW, &t) && write(m, "r", 1) == 1 && read(s, b, 64) == 1 && write(s, "\n", 1) == 1 && read(m, b, 64) == 1); }
static void t_forkpty_shell(void) { int m, s; pid_t c = forkpty(&m, 0, 0, 0); CHECK(c >= 0); if (!c) { execl("/bin/sh", "sh", "-c", "test -t 0 && read x && echo got-$x", (char *)0); _exit(9); } CHECK(write(m, "abc\n", 4) == 4); char b[256]; int n = 0, r; while (n < 255 && (r = read(m, b + n, 255 - n)) > 0) n += r; b[n] = 0; CHECK(strstr(b, "got-abc")); CHECK(waitpid(c, &s, 0) == c && s == 0); }
/* As VTE's terminals read: every read begins with what it is. */
static void t_pty_packet(void) { int m = posix_openpt(O_RDWR | O_NOCTTY), on = 1; CHECK(m >= 0 && !grantpt(m) && !unlockpt(m)); CHECK(!ioctl(m, TIOCPKT, &on)); on = 0; CHECK(!ioctl(m, TIOCGPKT, &on) && on == 1); int s = open(ptsname(m), O_RDWR | O_NOCTTY); CHECK(s >= 0); char b[16]; CHECK(write(s, "hi", 2) == 2 && read(m, b, 16) == 3 && !memcmp(b, "\0hi", 3)); CHECK(write(s, "abc", 3) == 3 && read(m, b, 3) == 3 && !memcmp(b, "\0ab", 3) && read(m, b, 16) == 2 && b[1] == 'c'); on = 0; CHECK(!ioctl(m, TIOCPKT, &on) && write(s, "x", 1) == 1 && read(m, b, 16) == 1 && b[0] == 'x'); }
static void t_pty_ctrl_c(void) { int m, s; pid_t c = forkpty(&m, 0, 0, 0); if (!c) { signal(SIGINT, SIG_DFL); pause(); _exit(0); } ms(60); CHECK(write(m, "\3", 1) == 1); CHECK(waitpid(c, &s, 0) == c && WIFSIGNALED(s) && WTERMSIG(s) == SIGINT); }
/* ---- system information */
static void t_proc_self(void) { char b[8192], w[64]; CHECK(slurp("/proc/self/status", b, 8192) > 0 && strstr(b, "\nPid:\t") && strstr(b, "VmRSS:") && strstr(b, "\nThreads:\t1\n")); sprintf(w, "/proc/%d/stat", getpid()); CHECK(slurp(w, b, 8192) > 0 && atoi(b) == getpid()); CHECK(slurp("/proc/self/maps", b, 8192) > 0 && strstr(b, "r-xp")); int n = readlink("/proc/self/exe", b, 100); CHECK(n > 0); CHECK(slurp("/proc/self/statm", b, 100) > 0 && slurp("/proc/self/limits", b, 8192) > 0 && slurp("/proc/self/mountinfo", b, 8192) > 0 && slurp("/proc/self/cgroup", b, 8192) > 0 && slurp("/proc/self/environ", b, 8192) >= 0 && slurp("/proc/self/auxv", b, 8192) > 0); }
static void t_proc_other(void) { char b[4096], w[64]; int p[2]; CHECK(!pipe(p)); pid_t c = fork(); if (!c) { close(p[1]); (void)!read(p[0], b, 1); _exit(0); } sprintf(w, "/proc/%d/cmdline", c); CHECK(slurp(w, b, 4096) > 0 && strstr(b, "conform")); int found = 0; DIR *d = opendir("/proc"); CHECK(d); struct dirent *e; while ((e = readdir(d))) found |= atoi(e->d_name) == c; closedir(d); close(p[1]); wait(0); CHECK(found); }
static void t_proc_system(void) { char b[16384]; const char *f[] = { "/proc/meminfo", "/proc/stat", "/proc/uptime", "/proc/loadavg", "/proc/cpuinfo", "/proc/mounts", "/proc/filesystems", "/proc/version", "/proc/net/dev", "/proc/sys/kernel/pid_max", "/proc/sys/vm/overcommit_memory", "/proc/sys/fs/inotify/max_user_watches", "/sys/devices/system/cpu/online", 0 }; for (int i = 0; f[i]; i++) if (slurp(f[i], b, sizeof b) <= 0) { printf("    %s\n", f[i]); fflush(stdout); _exit(1); } }
static void t_task_dir(void) { pthread_t t; pthread_create(&t, 0, canceled, 0); int n = 0; DIR *d = opendir("/proc/self/task"); CHECK(d); struct dirent *e; while ((e = readdir(d))) n += e->d_name[0] != '.'; CHECK(n == 2); }
static void t_rusage(void) { volatile long x = 0; double t = now(); while (now() - t < 0.1) x++; struct rusage r; CHECK(!getrusage(RUSAGE_SELF, &r)); double u = r.ru_utime.tv_sec + r.ru_utime.tv_usec / 1e6 + r.ru_stime.tv_sec + r.ru_stime.tv_usec / 1e6; CHECK(u > 0.05 && u < 1 && r.ru_maxrss > 100); struct timespec c; CHECK(!clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &c) && c.tv_nsec + c.tv_sec > 0); struct tms m; CHECK(times(&m) != (clock_t)-1); }
static void t_limits(void) { struct rlimit r; CHECK(!getrlimit(RLIMIT_STACK, &r) && r.rlim_cur >= 1 << 20); r.rlim_cur = 64; r.rlim_max = 1024; CHECK(!setrlimit(RLIMIT_NOFILE, &r)); int f, n = 0; while ((f = dup(1)) >= 0) n++; CHECK(errno == EMFILE && n < 64); CHECK(sysconf(_SC_NPROCESSORS_ONLN) >= 1 && sysconf(_SC_PHYS_PAGES) > 0); }
static void t_affinity(void) { cpu_set_t s; CHECK(!sched_getaffinity(0, sizeof s, &s) && CPU_COUNT(&s) >= 1); CHECK(sched_getcpu() >= 0); CHECK(!setpriority(PRIO_PROCESS, 0, 5) && getpriority(PRIO_PROCESS, 0) == 5); }
static void t_uname(void) { struct utsname u; CHECK(!uname(&u) && !strcmp(u.sysname, "Linux") && !strcmp(u.machine, "x86_64") && atoi(u.release) >= 5); }
static void t_clocks(void) { struct timespec a, b; for (int c = 0; c < 10; c++) if (c != 8 && c != 9) CHECK(!clock_gettime(c, &a)); CHECK(!clock_getres(CLOCK_MONOTONIC, &b) && b.tv_nsec >= 1); double t = now(); ms(20); t = now() - t; CHECK(t >= 0.02 && t < 0.1); CHECK(time(0) > 1600000000); }
static void t_stack_growth(void) { volatile char b[4 << 20]; for (size_t i = sizeof b; i; i -= i > 4096 ? 4096 : i) b[i - 1] = 1; CHECK(b[4095] == 1 || 1); }
static void t_exec_script(void) { put(at("sc"), "#!/bin/sh\necho \"$0 $1\" > \"$2\"\n"); CHECK(!chmod(at("sc"), 0755)); int s; pid_t c = fork(); if (!c) { execl(at("sc"), "x", "arg", at("so"), (char *)0); _exit(9); } CHECK(waitpid(c, &s, 0) == c && !s); char b[128]; CHECK(slurp(at("so"), b, 128) > 0 && strstr(b, "arg")); put(at("nx"), "x"); CHECK(execl(at("nx"), "nx", (char *)0) == -1 && errno == EACCES); }
/* ---- sandboxes: seccomp, namespaces, chroot */
#define LOAD(field) BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, field))
#define ON(nr, what) BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, nr, 0, 1), BPF_STMT(BPF_RET | BPF_K, what)
#define REST BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW)
#define CONFINE(flags, ...) ({ struct sock_filter f_[] = { __VA_ARGS__ }; struct sock_fprog g_ = { sizeof f_ / sizeof *f_, f_ }; syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, flags, &g_); })
static void t_seccomp_probe(void) { CHECK(prctl(PR_GET_SECCOMP) == 0); CHECK(prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, 0) == -1 && errno == EFAULT); CHECK(syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_TSYNC, 0) == -1 && errno == EFAULT);
    unsigned a = SECCOMP_RET_TRAP, b = 0x12340000; CHECK(!syscall(SYS_seccomp, SECCOMP_GET_ACTION_AVAIL, 0, &a)); CHECK(syscall(SYS_seccomp, SECCOMP_GET_ACTION_AVAIL, 0, &b) == -1 && errno == EOPNOTSUPP);
    CHECK(CONFINE(0, REST) == -1 && errno == EACCES); CHECK(!prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) && prctl(PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1); CHECK(CONFINE(0, LOAD(nr)) == -1 && errno == EINVAL); CHECK(!CONFINE(0, REST) && prctl(PR_GET_SECCOMP) == 2); }
static void t_seccomp_errno(void) { prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0); CHECK(!CONFINE(0, LOAD(nr), ON(SYS_getppid, SECCOMP_RET_ERRNO | 77), BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_dup, 0, 3), LOAD(args[0]), ON(1, SECCOMP_RET_ERRNO | 78), REST));
    CHECK(syscall(SYS_getppid) == -1 && errno == 77); CHECK(dup(1) == -1 && errno == 78); int d = dup(2); CHECK(d > 2); CHECK(!CONFINE(0, LOAD(nr), ON(SYS_getppid, SECCOMP_RET_ALLOW), ON(SYS_getuid, SECCOMP_RET_ERRNO), REST)); CHECK(syscall(SYS_getppid) == -1 && errno == 77 && syscall(SYS_getuid) == 0);
    int s; pid_t c = fork(); if (!c) _exit(!(syscall(SYS_getppid) == -1 && errno == 77)); CHECK(waitpid(c, &s, 0) == c && s == 0); char b[4096]; int f = open("/proc/self/status", O_RDONLY); ssize_t n = read(f, b, sizeof b - 1); CHECK(n > 0); b[n] = 0; CHECK(strstr(b, "\nSeccomp:\t2\n") && strstr(b, "\nNoNewPrivs:\t1\n")); }
static void on_sys(int s, siginfo_t *i, void *u) { (void)s; ucontext_t *c = u; got = *i; hits++; if (c->uc_mcontext.gregs[REG_RAX] == i->si_syscall) c->uc_mcontext.gregs[REG_RAX] = c->uc_mcontext.gregs[REG_RDI] * 2; }
static void t_seccomp_trap(void) { struct sigaction a = { .sa_sigaction = on_sys, .sa_flags = SA_SIGINFO | SA_NODEFER }; sigaction(SIGSYS, &a, 0); prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0); CHECK(!CONFINE(0, LOAD(nr), ON(SYS_close, SECCOMP_RET_TRAP | 5), REST));
    CHECK(syscall(SYS_close, 2100) == 4200 && hits == 1 && got.si_code == 1 && got.si_errno == 5 && got.si_syscall == SYS_close && got.si_arch == AUDIT_ARCH_X86_64 && got.si_call_addr); for (int i = 0; i < 1000; i++) CHECK(syscall(SYS_close, i) == 2 * i); }
static void t_seccomp_kill(void) { int s; pid_t c = fork(); if (!c) { prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0); CONFINE(0, LOAD(nr), ON(SYS_getppid, SECCOMP_RET_KILL_PROCESS), REST); syscall(SYS_getppid); _exit(0); } CHECK(waitpid(c, &s, 0) == c && WIFSIGNALED(s) && WTERMSIG(s) == SIGSYS);
    c = fork(); if (!c) { prctl(PR_SET_SECCOMP, SECCOMP_MODE_STRICT); syscall(SYS_write, 1, "", 0); syscall(SYS_getppid); syscall(SYS_exit, 0); } CHECK(waitpid(c, &s, 0) == c && WIFSIGNALED(s) && WTERMSIG(s) == SIGKILL); }
static void t_seccomp_arch(void) { int r = 0; prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0); CHECK(!CONFINE(0, LOAD(arch), BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AUDIT_ARCH_X86_64, 1, 0), BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | 9), REST)); __asm__ volatile("int $0x80" : "=a"(r) : "0"(20) : "memory", "cc", "r8", "r9", "r10", "r11"); CHECK(r == -9); }
static volatile int go; static void *confined(void *a) { while (!go) ms(1); errno = 0; return (void *)(long)(syscall(SYS_getppid) == -1 && errno == 77); }
static void t_seccomp_threads(void) { pthread_t t[4]; void *r; for (int i = 0; i < 4; i++) pthread_create(t + i, 0, confined, 0); ms(20); prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0); CHECK(!CONFINE(SECCOMP_FILTER_FLAG_TSYNC, LOAD(nr), ON(SYS_getppid, SECCOMP_RET_ERRNO | 77), REST)); go = 1; for (int i = 0; i < 4; i++) { pthread_join(t[i], &r); CHECK(r); } }
static void t_seccomp_exec(void) { int s; pid_t c = fork(); if (!c) { prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0); CONFINE(0, LOAD(nr), ON(SYS_exit_group, SECCOMP_RET_KILL_PROCESS), REST); execl("/proc/self/exe", "conform", "exit3", (char *)0); } CHECK(waitpid(c, &s, 0) == c && WIFSIGNALED(s) && WTERMSIG(s) == SIGSYS); }
static int put_file(const char *n, const char *t) { int f = open(n, O_WRONLY); int r = write(f, t, strlen(t)) == (ssize_t)strlen(t); close(f); return r; }
static int new_user(int flags) { char b[64]; int u = getuid(), g = getgid(); if (unshare(CLONE_NEWUSER | flags)) return 0; if (getuid() != 65534) return 0; if (!put_file("/proc/self/setgroups", "deny")) return 0; snprintf(b, 64, "%d %d 1", u, u); if (!put_file("/proc/self/uid_map", b)) return 0; snprintf(b, 64, "%d %d 1", g, g); return put_file("/proc/self/gid_map", b) && (int)getuid() == u && (int)getgid() == g; }
static int gone(const char *n) { struct stat s; return open(n, O_RDONLY) == -1 && (errno == ENOENT || errno == ESRCH) && stat(n, &s) == -1 && (errno == ENOENT || errno == ESRCH); }
static void t_user_namespace(void) { CHECK(unshare(CLONE_NEWNET) == -1 && errno == EPERM); CHECK(chroot("/") == -1 && errno == EPERM); CHECK(new_user(0)); CHECK(!put_file("/proc/self/uid_map", "0 0 1")); CHECK(!chroot("/"));
    struct __user_cap_header_struct h = { _LINUX_CAPABILITY_VERSION_3, 0 }; struct __user_cap_data_struct d[2]; CHECK(!syscall(SYS_capget, &h, d) && d[0].effective >> CAP_SYS_CHROOT & 1); memset(d, 0, sizeof d); CHECK(!syscall(SYS_capset, &h, d)); CHECK(chroot("/") == -1 && errno == EPERM); d[0].permitted = 1; CHECK(syscall(SYS_capset, &h, d) == -1 && errno == EPERM); }
static void t_chroot(void) { CHECK(new_user(0)); int own = open("/proc/self/status", O_RDONLY); mkdir(at("root"), 0755); mkdir(at("root/in"), 0755); close(open(at("root/in/file"), O_CREAT | O_WRONLY, 0644)); (void)!symlink("/in/file", at("root/link")); CHECK(!chroot(at("root")) && !chdir("/")); struct stat s; CHECK(!stat("/in/file", &s) && !stat("/link", &s) && S_ISREG(s.st_mode) && !stat("/../../in", &s)); CHECK(gone("/proc/self/status") && gone("/dev/null") && gone("/etc") && gone("../etc")); char b; CHECK(read(own, &b, 1) == 1); }
/* As Firefox does it: a helper that shares the root changes it to a folder that dies with the helper. */
static void t_chroot_nowhere(void) { CHECK(new_user(0)); int s; pid_t c = syscall(SYS_clone, CLONE_FS | SIGCHLD, 0, 0, 0, 0); if (!c) _exit(!(!chroot("/proc/self/fdinfo") && !chdir("/"))); CHECK(waitpid(c, &s, 0) == c && s == 0); CHECK(gone("/etc/passwd") && gone("/proc/self/status") && gone("/dev/null") && gone("/tmp")); CHECK(mkdir("/x", 0755) == -1); struct sockaddr_un a = { AF_UNIX, "" }; strcpy(a.sun_path, "/run/x"); CHECK(connect(socket(AF_UNIX, SOCK_STREAM, 0), (void *)&a, sizeof a) == -1 && (errno == ENOENT || errno == ESRCH)); }
static void t_net_namespace(void) { struct sockaddr_un a = { AF_UNIX, "\0conform-ns" }; socklen_t n = 2 + 11; int l = socket(AF_UNIX, SOCK_STREAM, 0); CHECK(!bind(l, (void *)&a, n) && !listen(l, 1)); int c = socket(AF_UNIX, SOCK_STREAM, 0); CHECK(!connect(c, (void *)&a, n)); CHECK(new_user(CLONE_NEWNET)); c = socket(AF_UNIX, SOCK_STREAM, 0); CHECK(connect(c, (void *)&a, n) == -1 && errno == ECONNREFUSED); CHECK(!bind(c, (void *)&a, n));
    struct sockaddr_in i = { .sin_family = AF_INET, .sin_port = htons(80), .sin_addr.s_addr = htonl(0x0a000202) }; CHECK(connect(socket(AF_INET, SOCK_STREAM, 0), (void *)&i, sizeof i) == -1 && errno == ENETUNREACH); CHECK(sendto(socket(AF_INET, SOCK_DGRAM, 0), "x", 1, 0, (void *)&i, sizeof i) == -1 && errno == ENETUNREACH); }
/* Flatpak keeps its user namespace as a file: what is mounted is the namespace, not the link to it. */
static void t_ns_mount(void) { char b[4096]; struct stat s; put(at("ns"), ""); CHECK(new_user(CLONE_NEWNS)); CHECK(!mount(0, "/", 0, MS_REC | MS_PRIVATE, 0)); CHECK(lstat("/proc/self/ns/user", &s) == 0 && S_ISLNK(s.st_mode)); CHECK(!mount("/proc/self/ns/user", at("ns"), 0, MS_BIND, 0)); CHECK(!lstat(at("ns"), &s) && S_ISREG(s.st_mode)); CHECK(readlink(at("ns"), b, 64) == -1 && errno == EINVAL); CHECK(realpath(at("ns"), b)); int f = open(at("ns"), O_RDONLY); CHECK(f >= 0); CHECK(setns(f, CLONE_NEWNET) == -1 && errno == EINVAL); close(f); CHECK(!umount(at("ns")) && !lstat(at("ns"), &s) && s.st_size == 0); }
/* And it shows the Wayland socket in another place, with a link to it where programs look. */
static void t_socket_link(void) { struct sockaddr_un a = { AF_UNIX, "" }, b = a; strcpy(a.sun_path, at("real")); int l = socket(AF_UNIX, SOCK_STREAM, 0); CHECK(!bind(l, (void *)&a, sizeof a) && !listen(l, 9)); mkdir(at("d1"), 0755); CHECK(!symlink("../real", at("d1/link"))); strcpy(b.sun_path, at("d1/link")); CHECK(!connect(socket(AF_UNIX, SOCK_STREAM, 0), (void *)&b, sizeof b)); CHECK(bind(socket(AF_UNIX, SOCK_STREAM, 0), (void *)&b, sizeof b) == -1 && errno == EADDRINUSE);
    CHECK(new_user(CLONE_NEWNS)); CHECK(!mount(0, "/", 0, MS_REC | MS_PRIVATE, 0)); put(at("shown"), ""); CHECK(!mount(at("real"), at("shown"), 0, MS_BIND, 0)); struct stat s; CHECK(!stat(at("shown"), &s) && S_ISSOCK(s.st_mode)); CHECK(!symlink("../shown", at("d1/there"))); strcpy(b.sun_path, at("d1/there")); CHECK(!connect(socket(AF_UNIX, SOCK_STREAM, 0), (void *)&b, sizeof b)); strcpy(b.sun_path, at("d1/nothing")); CHECK(connect(socket(AF_UNIX, SOCK_STREAM, 0), (void *)&b, sizeof b) == -1 && errno == ENOENT); }
static void t_pid_namespace(void) { int s; pid_t me = getpid(), c = syscall(SYS_clone, CLONE_NEWUSER | CLONE_NEWPID | SIGCHLD, 0, 0, 0, 0); if (!c) { handle(SIGUSR1, 0); int bad = getpid() != 1 || syscall(SYS_gettid) != 1 || kill(1, SIGUSR1) || hits != 1 || syscall(SYS_tgkill, 1, 1, SIGUSR1) || hits != 2; bad |= !(kill(me, 0) == -1 && errno == ESRCH); if (!fork()) { ms(3000); _exit(0); } _exit(bad); } double t = now(); CHECK(waitpid(c, &s, 0) == c && s == 0 && now() - t < 2); }
/* A shell with job control in there: everybody goes by the numbers inside, also a group whose first process is gone. */
static void t_pid_ns_jobs(void) { int s; pid_t c = syscall(SYS_clone, CLONE_NEWUSER | CLONE_NEWPID | SIGCHLD, 0, 0, 0, 0); if (!c) { int p[2], bad = 0; (void)!pipe(p); pid_t k = fork(); if (!k) { pid_t me = getpid(); (void)!write(p[1], &me, sizeof me); int r = setpgid(0, 0) || getpgrp() != me || getpgid(0) != me || getppid() != 1; if (!fork()) { pause(); _exit(0); } _exit(r); } pid_t told; bad |= read(p[0], &told, sizeof told) != sizeof told || told != k; bad |= (waitpid(k, &s, 0) != k || s) << 1; bad |= (kill(-k, 0) != 0) << 2; bad |= (kill(-k, SIGKILL) != 0) << 3; siginfo_t i; bad |= (waitid(P_ALL, 0, &i, WEXITED) || i.si_pid != k + 1) << 4;
        pid_t v = vfork(); if (!v) _exit(0); bad |= (v != k + 2 || waitpid(-1, 0, 0) != v) << 5; if (!(k = fork())) _exit(setsid() != getpid() || getsid(0) != getpid()); bad |= (waitpid(k, &s, 0) != k || s) << 6; _exit(bad); } CHECK(waitpid(c, &s, 0) == c && WIFEXITED(s)); if (s) printf("    %#x\n", WEXITSTATUS(s)); CHECK(!s); }
/* ---- 32-bit code in a 64-bit program, as Wine runs it */
extern char c32_start[], c32_code[], c32_end[];
__asm__(".text\nc32_start: push %rbx; push %rbp; mov %rsi,0x10002208; mov %rsp,0x10002200; mov $0x10001ff0,%esp; mov %edi,%fs; mov $0x2b,%eax; mov %eax,%ds; mov %eax,%es; mov $41,%ecx; lcall *0x10002100\n"
        "mov %eax,%ebx; xor %eax,%eax; mov %eax,%ds; mov %eax,%es; mov 0x10002200,%rsp; mov 0x10002208,%rsi; mov $0x1002,%edi; mov $158,%eax; syscall; mov %ebx,%eax; pop %rbp; pop %rbx; ret\n"
        ".code32\nc32_code: movl %fs:0x18,%eax; .byte 0x41; addl %ecx,%eax\n1: cmpl $0,0x10002300; je 1b; push %eax; mov $243,%eax; mov $0x10002400,%ebx; int $0x80; mov %eax,0x10002310; pop %eax; lret\n.code64\nc32_end:\n");
static void on_32(int s, siginfo_t *i, void *u) { (void)s; (void)i; ucontext_t *c = u; *(volatile int *)0x10002300 = (int)(c->uc_mcontext.gregs[REG_CSGSFS] & 0xffff); }
static void t_code32(void) { char *m = mmap((void *)0x10000000, 0x3000, 7, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0); CHECK(m == (void *)0x10000000); memcpy(m, c32_start, c32_end - c32_start); int r; unsigned *d = (void *)(m + 0x2000), old[2]; d[0] = -1; d[1] = 0x10001000; d[2] = 0xfffff; d[3] = 0x41;
    __asm__ volatile("int $0x80" : "=a"(r) : "0"(243), "b"(d) : "memory", "cc", "r8", "r9", "r10", "r11"); CHECK(r == 0 && d[0] >= 12 && d[0] <= 14); unsigned *d2 = (void *)(m + 0x2400); memcpy(d2, d, 16); d2[0] = -1; *(int *)(m + 0x1018) = 1000; *(unsigned *)(m + 0x2100) = 0x10000000 + (c32_code - c32_start); *(unsigned short *)(m + 0x2104) = 0x23; CHECK(!syscall(SYS_arch_prctl, 0x1003, old));
    static char stack[65536]; stack_t k = { stack, 0, sizeof stack }; sigaltstack(&k, 0); struct sigaction a = { .sa_sigaction = on_32, .sa_flags = SA_SIGINFO | SA_ONSTACK }; sigaction(SIGALRM, &a, 0); struct itimerval t = { { 0, 0 }, { 0, 60000 } }; pid_t other = fork(); if (!other) for (;;) go++; setitimer(ITIMER_REAL, &t, 0);
    r = ((int (*)(unsigned, unsigned long))m)(d[0] * 8 + 3, *(unsigned long *)old); kill(other, SIGKILL); CHECK(r == 1042); CHECK(*(int *)(m + 0x2300) == 0x23); CHECK(*(int *)(m + 0x2310) == 0 && d2[0] != d[0]); }

#define T(n) { #n, t_##n }
static const struct { const char *name; void (*run)(void); } tests[] = {
    T(wait_status), T(waitid_nowait), T(sigchld_info), T(kill_info), T(sigqueue), T(sa_restart), T(eintr), T(alarm), T(itimer_periodic), T(posix_timer), T(sigtimedwait), T(sigsuspend),
    T(stop_cont), T(process_group), T(setsid), T(fault_info), T(pdeathsig), T(spawn), T(popen), T(pidfd), T(subreaper),
    T(threads), T(cond_timeout), T(cancel), T(shared_futex), T(shared_mutex), T(robust_mutex), T(pi_mutex), T(named_sem), T(unmap_other_cpu), T(cow_threads),
    T(file_basic), T(append), T(dirs), T(links), T(mode_time), T(unlinked_open), T(tmpfile_named), T(opath), T(openat2), T(sparse), T(flock), T(fcntl_lock), T(mmap_file), T(mmap_sigbus), T(mremap), T(sendfile_splice), T(inotify), T(fifo), T(statvfs), T(fallocate_seek), T(openat_rel), T(rename_noreplace), T(tmpfile),
    T(pipe), T(sigpipe), T(unix_sock), T(unix_abstract), T(unix_dgram), T(scm_rights), T(scm_credentials), T(tcp_loopback), T(udp_loopback), T(ipv6_loopback), T(connect_refused), T(epoll), T(epoll_wakeup), T(signalfd), T(timerfd), T(select), T(memfd),
    T(sysv_shm), T(sysv_sem), T(posix_shm), T(pty), T(forkpty_shell), T(pty_ctrl_c), T(pty_packet),
    T(seccomp_probe), T(seccomp_errno), T(seccomp_trap), T(seccomp_kill), T(seccomp_arch), T(seccomp_threads), T(seccomp_exec), T(user_namespace), T(chroot), T(chroot_nowhere), T(net_namespace), T(pid_namespace), T(pid_ns_jobs), T(ns_mount), T(socket_link), T(code32),
    T(proc_self), T(proc_other), T(proc_system), T(task_dir), T(rusage), T(limits), T(affinity), T(uname), T(clocks), T(stack_growth), T(exec_script),
};
#define N (int)(sizeof tests / sizeof *tests)

/* ---- speed: each line is NAME VALUE UNIT, higher is better */
static int fa, fb; static long rounds;
static void *pong(void *a) { (void)a; for (long i = 0; i < rounds; i++) { while (__atomic_load_n(&fa, 5) == 0) futex(&fa, FUTEX_WAIT_PRIVATE, 0, 0); __atomic_store_n(&fa, 0, 5); __atomic_store_n(&fb, 1, 5); futex(&fb, FUTEX_WAKE_PRIVATE, 1, 0); } return 0; }
static void *burn(void *a) { volatile unsigned long x = 1; for (long i = 0; i < 60000000; i++) x = x * 3 + 1; return a; }
static void *sysload(void *a) { for (long i = 0; i < rounds; i++) syscall(SYS_getppid); return a; }
static void rate(const char *n, long c, double t) { printf("bench %-18s %10.0f /s\n", n, c / t); fflush(stdout); }
static void bench_spawn(void) { double t = now(); long n = 100; for (long i = 0; i < n; i++) { pid_t c; char *a[] = { "conform", "exit3", 0 }; posix_spawn(&c, "/proc/self/exe", 0, 0, a, environ); waitpid(c, 0, 0); } rate("spawn_dynamic", n, now() - t); }
static void bench(void) {
    double t; long i, n; char b[4096]; int p[2], q[2];
    n = 200000; t = now(); for (i = 0; i < n; i++) syscall(SYS_getppid); rate("syscall", n, now() - t);
    n = 2000000; struct timespec c; t = now(); for (i = 0; i < n; i++) clock_gettime(CLOCK_MONOTONIC, &c); rate("clock_gettime", n, now() - t);
    n = 20000; char *m = mmap(0, n * 4096, 3, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); t = now(); for (i = 0; i < n; i++) m[i * 4096] = 1; rate("page_fault", n, now() - t);
    n = 300; t = now(); for (i = 0; i < n; i++) { pid_t c = fork(); if (!c) _exit(0); waitpid(c, 0, 0); } rate("fork_80MB_exit", n, now() - t); munmap(m, 20000 * 4096);
    bench_spawn();
    n = 2000; t = now(); for (i = 0; i < n; i++) { pthread_t h; pthread_create(&h, 0, (void *(*)(void *))strlen, ""); pthread_join(h, 0); } rate("thread_create", n, now() - t);
    n = 10000; (void)!pipe(p); (void)!pipe(q); if (!fork()) { for (i = 0; i < n; i++) { (void)!read(p[0], b, 1); (void)!write(q[1], b, 1); } _exit(0); } t = now(); for (i = 0; i < n; i++) { (void)!write(p[1], b, 1); (void)!read(q[0], b, 1); } rate("pipe_roundtrip", n, now() - t); wait(0);
    rounds = n = 20000; pthread_t h; pthread_create(&h, 0, pong, 0); t = now(); for (i = 0; i < n; i++) { __atomic_store_n(&fa, 1, 5); futex(&fa, FUTEX_WAKE_PRIVATE, 1, 0); while (__atomic_load_n(&fb, 5) == 0) futex(&fb, FUTEX_WAIT_PRIVATE, 0, 0); __atomic_store_n(&fb, 0, 5); } rate("futex_roundtrip", n, now() - t); pthread_join(h, 0);
    n = 500; t = now(); for (i = 0; i < n; i++) { char f[128]; snprintf(f, 128, "%s/b%ld", dir, i); put(f, "hello"); } for (i = 0; i < n; i++) { char f[128]; snprintf(f, 128, "%s/b%ld", dir, i); unlink(f); } rate("file_create", n, now() - t);
    n = 256; int f = open(at("big"), O_RDWR | O_CREAT, 0600); static char mb[1 << 20]; t = now(); for (i = 0; i < 64; i++) (void)!write(f, mb, sizeof mb); for (int k = 0; k < 3; k++) { lseek(f, 0, 0); while (read(f, mb, sizeof mb) > 0) ; } printf("bench %-18s %10.0f MB/s\n", "file_io", n / (now() - t)); close(f);
    t = now(); burn(0); double one = now() - t; int cpus = sysconf(_SC_NPROCESSORS_ONLN); if (cpus > 8) cpus = 8; pthread_t h8[8]; t = now(); for (i = 0; i < cpus; i++) pthread_create(&h8[i], 0, burn, 0); for (i = 0; i < cpus; i++) pthread_join(h8[i], 0); printf("bench %-18s %10.2f x (%d cpus)\n", "thread_scaling", one * cpus / (now() - t), cpus);
    rounds = 50000; t = now(); for (i = 0; i < cpus; i++) pthread_create(&h8[i], 0, sysload, 0); for (i = 0; i < cpus; i++) pthread_join(h8[i], 0); rate("syscall_all_cpus", rounds * cpus, now() - t);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "exit3")) return 3;
    if (argc > 1 && !strcmp(argv[1], "spawnbench")) { bench_spawn(); printf("BENCH: done\n"); return 0; }
    setvbuf(stdout, 0, _IOLBF, 0); snprintf(dir, sizeof dir, "/tmp/conform.%d", getpid()); mkdir("/tmp", 01777);
    if (mkdir(dir, 0755)) { perror(dir); return 2; }
    int bad = 0, ran = 0, all = argc < 2 || !strcmp(argv[1], "all");
    for (int i = 0; i < N; i++) {
        int want = all; for (int a = 1; a < argc; a++) want |= !strcmp(argv[a], tests[i].name);
        if (!want) continue;
        ran++; fflush(stdout); int s = -1; pid_t p = fork();
        if (!p) { setpgid(0, 0); tests[i].run(); _exit(0); }
        double t = now(); pid_t r; while ((r = waitpid(p, &s, WNOHANG)) == 0 && now() - t < 4) ms(2);
        if (r != p) { kill(-p, SIGKILL); kill(p, SIGKILL); waitpid(p, 0, 0); printf("GAP  %s: timed out\n", tests[i].name); bad++; continue; }
        if (WIFSIGNALED(s)) printf("GAP  %s: killed by signal %d\n", tests[i].name, WTERMSIG(s)), bad++;
        else if (s) printf("GAP  %s\n", tests[i].name), bad++;
        else printf("ok   %s\n", tests[i].name);
        kill(-p, SIGKILL);
    }
    if (ran) printf("CONFORM: %d of %d ok\n", ran - bad, ran);
    if (argc > 1 && (!strcmp(argv[1], "bench") || !strcmp(argv[argc - 1], "bench"))) { bench(); printf("BENCH: done\n"); }
    return bad != 0;
}
