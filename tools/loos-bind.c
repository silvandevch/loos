/* loos-bind SRC:DST ... -- /program args: run a program with directories of another system bound over ours, in its
 * own mount namespace (a snap's base, a Flatpak runtime). Static, so it keeps working while /usr is replaced.
 * No isolation: this gives the program its libraries, it does not confine it. */
typedef long i64;

static i64 sc(i64 n, i64 a, i64 b, i64 c, i64 d, i64 e)
{
    i64 r;
    register i64 r10 __asm__("r10") = d;
    register i64 r8 __asm__("r8") = e;
    __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8) : "rcx", "r11", "memory");
    return r;
}
static void die(const char *what, const char *arg)
{
    const char *parts[] = { "loos-bind: ", what, " ", arg, "\n" };
    for (int i = 0; i < 5; i++) { i64 n = 0; while (parts[i][n]) n++; sc(1, 2, (i64)parts[i], n, 0, 0); }
    sc(231, 127, 0, 0, 0, 0);
}

static void put(const char *file, const char *text, i64 n)
{
    i64 f = sc(2, (i64)file, 1, 0, 0, 0);                                       /* O_WRONLY */
    if (f < 0 || sc(1, f, (i64)text, n, 0, 0) != n) die("cannot write", file);
    sc(3, f, 0, 0, 0, 0);
}
/* "ID ID 1" */
static void map(const char *file, i64 id)
{
    char t[32]; int n = 0, d[12], k;
    for (int twice = 0; twice < 2; twice++) {
        i64 v = id;
        k = 0;
        do d[k++] = (int)(v % 10); while (v /= 10);
        while (k) t[n++] = (char)('0' + d[--k]);
        t[n++] = ' ';
    }
    t[n++] = '1';
    put(file, t, n);
}

__attribute__((used)) static void run(i64 *sp)
{
    i64 argc = sp[0];
    char **argv = (char **)(sp + 1), **envp = argv + argc + 1;
    /* Mounting takes rights that a user has in a namespace of their own. The user stays who they are in it. */
    i64 uid = sc(102, 0, 0, 0, 0, 0), gid = sc(104, 0, 0, 0, 0, 0);
    if (sc(272, 0x10020000, 0, 0, 0, 0) != 0) die("cannot unshare", "");       /* CLONE_NEWUSER | CLONE_NEWNS */
    put("/proc/self/setgroups", "deny", 4);
    map("/proc/self/uid_map", uid);
    map("/proc/self/gid_map", gid);
    int i = 1;
    for (; i < argc && !(argv[i][0] == '-' && argv[i][1] == '-' && !argv[i][2]); i++) {
        char *dst = argv[i];
        while (*dst && *dst != ':') dst++;
        if (!*dst) die("not SRC:DST:", argv[i]);
        *dst++ = 0;
        if (sc(165, (i64)argv[i], (i64)dst, (i64)"none", 0x1000, 0) != 0) die("cannot bind", argv[i]);   /* MS_BIND */
    }
    if (++i >= argc) die("no program", "");
    sc(59, (i64)argv[i], (i64)(argv + i), (i64)envp, 0, 0);
    die("cannot run", argv[i]);
}
__attribute__((naked)) void _start(void) { __asm__ volatile("mov %rsp,%rdi; and $-16,%rsp; call run"); }
