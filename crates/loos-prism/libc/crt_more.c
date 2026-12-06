/* Process helpers and `heapsort` that macOS programs import but the rest of Prism's runtime did
 * not define yet. popen/system run /bin/sh through the ordinary LoOS fork/exec path; when the
 * image has no shell the child exits 127, exactly as macOS would. */
#include "prism.h"

/* ---------------------------------------------------------------- heapsort */

static void swap_bytes(unsigned char *a, unsigned char *b, size_t n, unsigned char *tmp) {
    memcpy(tmp, a, n);
    memcpy(a, b, n);
    memcpy(b, tmp, n);
}

static void sift(unsigned char *base, size_t start, size_t end, size_t size,
                 int (*cmp)(const void *, const void *), unsigned char *tmp) {
    size_t root = start;
    while (root * 2 + 1 <= end) {
        size_t child = root * 2 + 1;
        if (child + 1 <= end && cmp(base + child * size, base + (child + 1) * size) < 0)
            child++;
        if (cmp(base + root * size, base + child * size) < 0) {
            swap_bytes(base + root * size, base + child * size, size, tmp);
            root = child;
        } else {
            return;
        }
    }
}

void heapsort(void *base, size_t n, size_t size, int (*cmp)(const void *, const void *)) {
    if (!base || n < 2 || size == 0 || !cmp)
        return;
    unsigned char *b = base;
    unsigned char *tmp = malloc(size);
    if (!tmp)
        return;
    size_t start = (n - 2) / 2;
    for (;;) {
        sift(b, start, n - 1, size, cmp, tmp);
        if (start == 0)
            break;
        start--;
    }
    size_t end = n - 1;
    while (end > 0) {
        swap_bytes(b, b + end * size, size, tmp);
        end--;
        sift(b, 0, end, size, cmp, tmp);
    }
    free(tmp);
}

/* ---------------------------------------------------------------- popen/pclose/system */

struct popen_slot {
    FILE *f;
    pid_t pid;
};
static struct popen_slot popen_slots[16];

int pipe(int[2]);
pid_t fork(void);
int dup2(int, int);
int execv(const char *, char *const[]);
int waitpid(pid_t, int *, int);
void _exit(int) __attribute__((noreturn));
FILE *fdopen(int, const char *);
int fclose(FILE *);

FILE *popen(const char *cmd, const char *mode) {
    if (!cmd || !mode)
        return 0;
    int fds[2];
    if (pipe(fds) != 0)
        return 0;
    int reading = mode[0] == 'r';
    pid_t pid = fork();
    if (pid < 0) {
        close(fds[0]);
        close(fds[1]);
        return 0;
    }
    if (pid == 0) {
        if (reading) {
            dup2(fds[0], 0);
        } else {
            dup2(fds[1], 1);
        }
        close(fds[0]);
        close(fds[1]);
        char *argv[4] = {(char *)"sh", (char *)"-c", (char *)cmd, 0};
        execv("/bin/sh", argv);
        _exit(127);
    }
    int keep = reading ? fds[0] : fds[1];
    int drop = reading ? fds[1] : fds[0];
    close(drop);
    FILE *f = fdopen(keep, mode);
    if (!f) {
        close(keep);
        waitpid(pid, 0, 0);
        return 0;
    }
    for (int i = 0; i < 16; i++) {
        if (!popen_slots[i].f) {
            popen_slots[i].f = f;
            popen_slots[i].pid = pid;
            return f;
        }
    }
    fclose(f);
    waitpid(pid, 0, 0);
    errno = ENOMEM;
    return 0;
}

int pclose(FILE *f) {
    pid_t pid = -1;
    for (int i = 0; i < 16; i++) {
        if (popen_slots[i].f == f) {
            pid = popen_slots[i].pid;
            popen_slots[i].f = 0;
            break;
        }
    }
    fclose(f);
    if (pid < 0)
        return -1;
    int status = 0;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR)
            return -1;
    }
    return status;
}

int system(const char *cmd) {
    if (!cmd)
        return 1;
    pid_t pid = fork();
    if (pid < 0)
        return -1;
    if (pid == 0) {
        char *argv[4] = {(char *)"sh", (char *)"-c", (char *)cmd, 0};
        execv("/bin/sh", argv);
        _exit(127);
    }
    int status = 0;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR)
            return -1;
    }
    return status;
}
