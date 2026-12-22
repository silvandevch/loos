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

__attribute__((used)) static void run(i64 *sp)
{
    i64 argc = sp[0];
    char **argv = (char **)(sp + 1), **envp = argv + argc + 1;
    if (sc(272, 0x20000, 0, 0, 0, 0) != 0) die("cannot unshare", "");          /* CLONE_NEWNS */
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
