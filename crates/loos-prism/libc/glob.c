/* glob(3): pathname expansion with fnmatch, one component at a time. Brace expansion is left to
 * the shell; `~` is expanded when GLOB_TILDE is set. */
#include "prism.h"

typedef struct {
    size_t gl_pathc;
    char **gl_pathv;
    size_t gl_offs;
    int gl_flags;
} glob_t;

#define GLOB_APPEND 0x20
#define GLOB_DOOFFS 0x8
#define GLOB_MARK 0x2
#define GLOB_NOCHECK 0x10
#define GLOB_NOSORT 0x4
#define GLOB_TILDE 0x200
#define GLOB_NOSPACE 1
#define GLOB_ABORTED 2
#define GLOB_NOMATCH 3

#define FNM_PATHNAME 0x2
#define FNM_PERIOD 0x4
int fnmatch(const char *, const char *, int);
void qsort(void *, size_t, size_t, int (*)(const void *, const void *));
char *getenv(const char *);

struct prism_dir;
typedef struct prism_dir DIR;
struct prism_dirent {
    unsigned long long d_ino, d_seekoff;
    unsigned short d_reclen, d_namlen;
    unsigned char d_type;
    char d_name[1024];
};
DIR *opendir(const char *);
struct prism_dirent *readdir(DIR *);
int closedir(DIR *);
int lstat(const char *, void *);

struct list {
    char **v;
    size_t n, cap;
};

static int push(struct list *l, char *s) {
    if (l->n == l->cap) {
        size_t cap = l->cap ? l->cap * 2 : 16;
        char **v = realloc(l->v, cap * sizeof(char *));
        if (!v) return -1;
        l->v = v;
        l->cap = cap;
    }
    l->v[l->n++] = s;
    return 0;
}

static void free_list(struct list *l) {
    for (size_t i = 0; i < l->n; i++) free(l->v[i]);
    free(l->v);
    l->v = 0;
    l->n = l->cap = 0;
}

static int magic(const char *s) { for (; *s; s++) if (*s == '*' || *s == '?' || *s == '[') return 1; return 0; }

static char *join(const char *a, const char *b) {
    size_t la = strlen(a), lb = strlen(b);
    int slash = la > 0 && a[la - 1] != '/';
    char *p = malloc(la + lb + 2);
    if (!p) return 0;
    memcpy(p, a, la);
    if (slash) p[la++] = '/';
    memcpy(p + la, b, lb + 1);
    return p;
}

static int cmp(const void *a, const void *b) {
    return strcmp(*(const char *const *)a, *(const char *const *)b);
}

static int expand(struct list *in, const char *comp, int flags, int last) {
    struct list out = {0};
    if (!magic(comp)) {
        for (size_t i = 0; i < in->n; i++) {
            char *p = join(in->v[i], comp);
            if (!p || push(&out, p) < 0) { free_list(&out); return -1; }
        }
        free_list(in);
        *in = out;
        return 0;
    }
    for (size_t i = 0; i < in->n; i++) {
        const char *dir = in->v[i][0] ? in->v[i] : ".";
        DIR *d = opendir(dir);
        if (!d) continue;
        struct prism_dirent *de;
        while ((de = readdir(d)) != 0) {
            const char *name = de->d_name;
            if (name[0] == '.' && comp[0] != '.') continue;
            if (fnmatch(comp, name, FNM_PATHNAME)) continue;
            char *p = join(in->v[i], name);
            if (!p || push(&out, p) < 0) { closedir(d); free_list(&out); return -1; }
        }
        closedir(d);
    }
    free_list(in);
    *in = out;
    (void)last;
    return 0;
}

int glob(const char *pattern, int flags, int (*errfunc)(const char *, int), glob_t *pglob) {
    (void)errfunc;
    if (!pattern || !pglob) return GLOB_NOMATCH;
    char *pat = strdup(pattern);
    if (!pat) return GLOB_NOSPACE;
    if ((flags & GLOB_TILDE) && pat[0] == '~') {
        char *home = getenv("HOME");
        if (home && (pat[1] == 0 || pat[1] == '/')) {
            char *n = join(home, pat + 1);
            free(pat);
            if (!n) return GLOB_NOSPACE;
            pat = n;
        }
    }
    int absolute = pat[0] == '/';
    struct list paths = {0};
    char *root = strdup(absolute ? "/" : "");
    if (!root || push(&paths, root) < 0) { free(pat); return GLOB_NOSPACE; }

    char *p = pat;
    while (*p == '/') p++;
    int last = 0;
    while (*p) {
        char *slash = strchr(p, '/');
        if (slash) *slash = 0;
        last = slash == 0 || slash[1] == 0;
        if (expand(&paths, p, flags, last) < 0) { free(pat); free_list(&paths); return GLOB_NOSPACE; }
        if (!slash) break;
        p = slash + 1;
        while (*p == '/') p++;
        if (!*p) last = 1;
    }
    if (paths.n == 0 && (flags & GLOB_NOCHECK)) {
        char *c = strdup(pattern);
        if (!c || push(&paths, c) < 0) { free(pat); free_list(&paths); return GLOB_NOSPACE; }
    }
    if (paths.n == 0) { free(pat); return GLOB_NOMATCH; }
    if (!(flags & GLOB_NOSORT)) qsort(paths.v, paths.n, sizeof(char *), cmp);

    size_t offs = (flags & GLOB_DOOFFS) ? pglob->gl_offs : 0;
    size_t base = (flags & GLOB_APPEND) ? pglob->gl_pathc : 0;
    char **v = realloc((flags & GLOB_APPEND) ? pglob->gl_pathv : 0, (offs + base + paths.n + 1) * sizeof(char *));
    if (!v) { free(pat); free_list(&paths); return GLOB_NOSPACE; }
    if (!(flags & GLOB_APPEND)) for (size_t i = 0; i < offs; i++) v[i] = 0;
    for (size_t i = 0; i < paths.n; i++) {
        char *s = paths.v[i];
        if (flags & GLOB_MARK) {
            unsigned char st[144] __attribute__((aligned(8)));
            if (lstat(s, st) == 0 && (*(unsigned short *)(st + 4) & 0170000) == 0040000) {
                size_t n = strlen(s);
                char *t = malloc(n + 2);
                if (t) { memcpy(t, s, n); t[n] = '/'; t[n + 1] = 0; free(s); s = t; }
            }
        }
        v[offs + base + i] = s;
    }
    v[offs + base + paths.n] = 0;
    pglob->gl_pathv = v;
    pglob->gl_pathc = base + paths.n;
    pglob->gl_flags = flags;
    free(paths.v);
    free(pat);
    return 0;
}

void globfree(glob_t *pglob) {
    if (!pglob || !pglob->gl_pathv) return;
    size_t offs = (pglob->gl_flags & GLOB_DOOFFS) ? pglob->gl_offs : 0;
    for (size_t i = 0; i < pglob->gl_pathc; i++) free(pglob->gl_pathv[offs + i]);
    free(pglob->gl_pathv);
    pglob->gl_pathv = 0;
    pglob->gl_pathc = 0;
}
