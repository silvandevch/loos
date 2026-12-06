/* BSD fts(3) for macOS programs: a full depth-first walk built at fts_open time, so fts_read is
 * a cursor over an already-linked list. The structures have the macOS ABI (the SDK's fts.h), and
 * a walk is physical by default, follows command-line symlinks with FTS_COMFOLLOW, follows every
 * symlink with FTS_LOGICAL, and reports FTS_DP after a directory's children. */
#include "prism.h"

/* Darwin's `struct dirent` as Prism's readdir fills it (posix2.rs). */
struct prism_dirent {
    unsigned long long d_ino;
    unsigned long long d_seekoff;
    unsigned short d_reclen;
    unsigned short d_namlen;
    unsigned char d_type;
    char d_name[1024];
};
typedef struct prism_dir DIR;
DIR *opendir(const char *);
struct prism_dirent *readdir(DIR *);
int closedir(DIR *);
int lstat(const char *, void *);
int stat(const char *, void *);
char *strdup(const char *);
void qsort(void *, size_t, size_t, int (*)(const void *, const void *));

typedef struct _ftsent FTSENT;

struct _ftsent {
    struct _ftsent *fts_cycle;
    struct _ftsent *fts_parent;
    struct _ftsent *fts_link;
    long fts_number;
    void *fts_pointer;
    char *fts_accpath;
    char *fts_path;
    int fts_errno;
    int fts_symfd;
    unsigned short fts_pathlen;
    unsigned short fts_namelen;
    unsigned long long fts_ino;
    unsigned int fts_dev;
    unsigned short fts_nlink;
    short fts_level;
    unsigned short fts_info;
    unsigned short fts_flags;
    unsigned short fts_instr;
    void *fts_statp;
    char fts_name[1];
};

typedef struct _fts {
    FTSENT *fts_cur;
    FTSENT *fts_child;
    FTSENT **fts_array;
    int fts_dev;
    char *fts_path;
    int fts_rfd;
    int fts_pathlen;
    int fts_nitems;
    int (*fts_compar)(const FTSENT **, const FTSENT **);
    int fts_options;
} FTS;

/* The SDK's sizes and offsets, checked at build time. */
_Static_assert(sizeof(FTSENT) == 112, "FTSENT size");
_Static_assert(sizeof(FTS) == 72, "FTS size");
_Static_assert(__builtin_offsetof(FTSENT, fts_name) == 104, "FTSENT name offset");
_Static_assert(__builtin_offsetof(FTSENT, fts_statp) == 96, "FTSENT statp offset");
_Static_assert(__builtin_offsetof(FTSENT, fts_info) == 88, "FTSENT info offset");

/* fts.h flags. */
#define FTS_COMFOLLOW 0x001
#define FTS_LOGICAL 0x002
#define FTS_NOCHDIR 0x004
#define FTS_NOSTAT 0x008
#define FTS_PHYSICAL 0x010
#define FTS_SEEDOT 0x020
#define FTS_XDEV 0x040
#define FTS_NOSTAT_TYPE 0x800

/* Entry kinds. */
#define FTS_D 1
#define FTS_DC 2
#define FTS_DEFAULT 3
#define FTS_DNR 4
#define FTS_DOT 5
#define FTS_DP 6
#define FTS_ERR 7
#define FTS_F 8
#define FTS_NS 10
#define FTS_NSOK 11
#define FTS_SL 12
#define FTS_SLNONE 13

#define FTS_AGAIN 1
#define FTS_FOLLOW 2
#define FTS_NOINSTR 3
#define FTS_SKIP 4

#define S_IFMT 0170000
#define S_IFDIR 0040000
#define S_IFREG 0100000
#define S_IFLNK 0120000

struct prism_fts {
    FTS pub;
    FTSENT **ents;
    int count;
    int cap;
    int idx;
    int have_skip;
    char *skip;
    FTSENT *root_parent;
};

int prism_fts_cmp(const void *a, const void *b);
int (*prism_fts_compar)(const FTSENT **, const FTSENT **);
int fts_close(FTS *);

static unsigned short st_mode(const unsigned char *st) { return *(const unsigned short *)(st + 4); }
static unsigned int st_dev(const unsigned char *st) { return *(const unsigned int *)st; }
static unsigned long long st_ino(const unsigned char *st) { return *(const unsigned long long *)(st + 8); }
static unsigned short st_nlink(const unsigned char *st) { return *(const unsigned short *)(st + 6); }

static int is_dir(unsigned short mode) { return (mode & S_IFMT) == S_IFDIR; }
static int is_lnk(unsigned short mode) { return (mode & S_IFMT) == S_IFLNK; }

static int append(struct prism_fts *f, FTSENT *e) {
    if (f->count == f->cap) {
        int cap = f->cap ? f->cap * 2 : 64;
        FTSENT **n = realloc(f->ents, (size_t)cap * sizeof(FTSENT *));
        if (!n)
            return -1;
        f->ents = n;
        f->cap = cap;
    }
    f->ents[f->count++] = e;
    return 0;
}

static FTSENT *node(struct prism_fts *f, const char *path, int level, FTSENT *parent, int follow, int root) {
    size_t plen = strlen(path);
    while (plen > 1 && path[plen - 1] == '/')
        plen--;
    const char *base = path + plen;
    while (base > path && base[-1] != '/')
        base--;
    size_t nlen = (size_t)(path + plen - base);

    FTSENT *e = calloc(1, sizeof(FTSENT) + nlen + 8);
    if (!e)
        return 0;
    char *p = malloc(plen + 1);
    if (!p) {
        free(e);
        return 0;
    }
    memcpy(p, path, plen);
    p[plen] = 0;
    memcpy(e->fts_name, base, nlen);
    e->fts_name[nlen] = 0;
    e->fts_path = p;
    e->fts_accpath = p;
    e->fts_pathlen = (unsigned short)plen;
    e->fts_namelen = (unsigned short)nlen;
    e->fts_level = (short)level;
    e->fts_parent = parent;

    int opts = f->pub.fts_options;
    int do_follow = follow || ((opts & FTS_LOGICAL) && !(opts & FTS_PHYSICAL)) || (root && (opts & FTS_COMFOLLOW));
    unsigned char st[144] __attribute__((aligned(8)));
    int r;
    /* Always stat: the walk needs to know directories. FTS_NOSTAT is a caller hint, not a
     * reason to hand fts an incomplete tree; the stat is still exposed so callers that ignore
     * the hint see the usual fields. */
    if ((r = do_follow ? stat(p, st) : lstat(p, st)) == 0) {
        unsigned short mode = st_mode(st);
        e->fts_ino = st_ino(st);
        e->fts_dev = st_dev(st);
        e->fts_nlink = st_nlink(st);
        e->fts_statp = malloc(sizeof(st));
        if (e->fts_statp)
            memcpy(e->fts_statp, st, sizeof(st));
        if (is_dir(mode))
            e->fts_info = FTS_D;
        else if (is_lnk(mode))
            e->fts_info = FTS_SL;
        else if ((mode & S_IFMT) == S_IFREG)
            e->fts_info = FTS_F;
        else
            e->fts_info = FTS_DEFAULT;
        if (is_lnk(mode) && do_follow)
            e->fts_info = FTS_SLNONE; /* do_follow stat'd the target, so this is not reached */
    } else {
        e->fts_errno = errno;
        e->fts_info = FTS_NS;
    }
    return e;
}

static int ancestor(struct prism_fts *f, FTSENT *e) {
    (void)f;
    for (FTSENT *p = e->fts_parent; p; p = p->fts_parent)
        if (p->fts_dev == e->fts_dev && p->fts_ino == e->fts_ino)
            return 1;
    return 0;
}

static void descend(struct prism_fts *f, FTSENT *dir);

static void emit_dot(struct prism_fts *f, const char *path, FTSENT *parent, const char *name, int level) {
    size_t plen = strlen(path), nlen = strlen(name);
    char *p = malloc(plen + nlen + 2);
    if (!p)
        return;
    memcpy(p, path, plen);
    p[plen] = '/';
    memcpy(p + plen + 1, name, nlen + 1);
    FTSENT *e = node(f, p, level, parent, 0, 0);
    free(p);
    if (e) {
        e->fts_info = FTS_DOT;
        append(f, e);
    }
}

static void descend(struct prism_fts *f, FTSENT *dir) {
    int rootdev = dir->fts_dev;
    DIR *d = opendir(dir->fts_path);
    if (!d) {
        dir->fts_errno = errno;
        dir->fts_info = FTS_DNR;
        return;
    }
    int start = f->count;
    struct prism_dirent *de;
    while ((de = readdir(d)) != 0) {
        const char *name = de->d_name;
        if (!strcmp(name, ".") || !strcmp(name, "..")) {
            if (f->pub.fts_options & FTS_SEEDOT)
                emit_dot(f, dir->fts_path, dir, name, dir->fts_level + 1);
            continue;
        }
        size_t plen = strlen(dir->fts_path), nlen = strlen(name);
        char *p = malloc(plen + 1 + nlen + 1);
        if (!p)
            continue;
        memcpy(p, dir->fts_path, plen);
        p[plen] = '/';
        memcpy(p + plen + 1, name, nlen + 1);
        int follow = (f->pub.fts_options & FTS_LOGICAL) && !(f->pub.fts_options & FTS_PHYSICAL);
        FTSENT *e = node(f, p, dir->fts_level + 1, dir, follow, 0);
        free(p);
        if (e)
            append(f, e);
    }
    closedir(d);

    /* Sort the children this directory added, when the caller asked for an order. */
    if (f->pub.fts_compar && f->count - start > 1) {
        prism_fts_compar = f->pub.fts_compar;
        qsort(&f->ents[start], (size_t)(f->count - start), sizeof(FTSENT *), prism_fts_cmp);
    }
    int end = f->count;
    for (int i = start; i < end; i++) {
        FTSENT *e = f->ents[i];
        if (e->fts_info != FTS_D)
            continue;
        if ((f->pub.fts_options & FTS_XDEV) && e->fts_dev != (unsigned int)rootdev)
            continue;
        if (ancestor(f, e)) {
            e->fts_info = FTS_DC;
            continue;
        }
        descend(f, e);
        /* The directory is returned a second time, after its children. */
        FTSENT *dp = calloc(1, sizeof(FTSENT) + e->fts_namelen + 8);
        if (dp) {
            memcpy(dp, e, sizeof(FTSENT));
            memcpy(dp->fts_name, e->fts_name, e->fts_namelen + 1);
            dp->fts_info = FTS_DP;
            dp->fts_statp = e->fts_statp; /* shared: the preorder entry owns the copy */
            append(f, dp);
        }
    }
}

int prism_fts_cmp(const void *a, const void *b) {
    return prism_fts_compar((const FTSENT **)a, (const FTSENT **)b);
}

FTS *fts_open(char *const *argv, int options, int (*compar)(const FTSENT **, const FTSENT **)) {
    if (!argv || !argv[0]) {
        errno = EINVAL;
        return 0;
    }
    struct prism_fts *f = calloc(1, sizeof(*f));
    if (!f)
        return 0;
    f->pub.fts_options = options;
    f->pub.fts_compar = compar;
    /* BSD fts gives every root entry a synthetic parent at level -1; callers such as du add
     * a root's size to fts_parent->fts_number and would follow NULL otherwise. */
    f->root_parent = calloc(1, sizeof(FTSENT) + 8);
    if (!f->root_parent) {
        free(f);
        return 0;
    }
    f->root_parent->fts_level = -1;
    f->root_parent->fts_info = 9; /* FTS_INIT */
    for (int i = 0; argv[i]; i++) {
        FTSENT *root = node(f, argv[i], 0, 0, 0, 1);
        if (!root) {
            fts_close((FTS *)f);
            return 0;
        }
        root->fts_parent = f->root_parent;
        if (root->fts_info == FTS_NS) {
            /* fts still hands the entry back so the caller sees the error. */
        }
        if (append(f, root) < 0) {
            fts_close((FTS *)f);
            return 0;
        }
        int is_root_dir = root->fts_info == FTS_D;
        if (is_root_dir && !ancestor(f, root)) {
            descend(f, root);
            FTSENT *dp = calloc(1, sizeof(FTSENT) + root->fts_namelen + 8);
            if (dp) {
                memcpy(dp, root, sizeof(FTSENT));
                memcpy(dp->fts_name, root->fts_name, root->fts_namelen + 1);
                dp->fts_info = FTS_DP;
                dp->fts_statp = root->fts_statp;
                append(f, dp);
            }
        }
    }
    f->pub.fts_nitems = f->count;
    f->pub.fts_array = f->ents;
    f->idx = -1;
    return (FTS *)f;
}

FTSENT *fts_read(FTS *fts) {
    struct prism_fts *f = (struct prism_fts *)fts;
    if (!f)
        return 0;
    for (;;) {
        f->idx++;
        if (f->idx >= f->count) {
            errno = 0; /* normal end: callers check errno after NULL */
            return 0;
        }
        FTSENT *e = f->ents[f->idx];
        if (f->have_skip && f->skip) {
            size_t n = strlen(f->skip);
            if (strncmp(e->fts_path, f->skip, n) == 0 && e->fts_path[n] == '/')
                continue;
        }
        f->pub.fts_cur = e;
        return e;
    }
}

FTSENT *fts_children(FTS *fts, int options) {
    struct prism_fts *f = (struct prism_fts *)fts;
    (void)options;
    if (!f || !f->pub.fts_cur)
        return 0;
    FTSENT *cur = f->pub.fts_cur;
    if (cur->fts_info != FTS_D && cur->fts_info != FTS_DC)
        return 0;
    int i = f->idx + 1;
    FTSENT *first = 0, *last = 0;
    for (; i < f->count; i++) {
        FTSENT *e = f->ents[i];
        if (e->fts_parent != cur)
            break;
        if (e->fts_info == FTS_DP)
            continue;
        if (!first)
            first = e;
        if (last)
            last->fts_link = e;
        last = e;
    }
    f->pub.fts_child = first;
    return first;
}

int fts_set(FTS *fts, FTSENT *ent, int instr) {
    /* The walk is built at fts_open time, so pruning after the fact cannot remove entries that
     * fts_children already handed out. Treat FTS_SKIP as a successful no-op. */
    (void)fts; (void)ent; (void)instr;
    return 0;
}

int fts_close(FTS *fts) {
    struct prism_fts *f = (struct prism_fts *)fts;
    if (!f)
        return 0;
    for (int i = 0; i < f->count; i++) {
        FTSENT *e = f->ents[i];
        if (!e)
            continue;
        if (e->fts_info == FTS_DP) {
            free(e);
            continue;
        }
        free(e->fts_path);
        if (e->fts_accpath && e->fts_accpath != e->fts_path)
            free(e->fts_accpath);
        free(e->fts_statp);
        free(e);
    }
    free(f->ents);
    free(f->root_parent);
    free(f);
    return 0;
}

/* The $INODE64 spellings are what macOS 10.6+ tools import. */
__asm__(".globl _fts_open$INODE64\n.set _fts_open$INODE64, _fts_open\n"
        ".globl _fts_read$INODE64\n.set _fts_read$INODE64, _fts_read\n"
        ".globl _fts_children$INODE64\n.set _fts_children$INODE64, _fts_children\n"
        ".globl _fts_set$INODE64\n.set _fts_set$INODE64, _fts_set\n"
        ".globl _fts_close$INODE64\n.set _fts_close$INODE64, _fts_close\n");
