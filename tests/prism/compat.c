/* ABI/CLI probe for Prism: fts, POSIX regex, libm, setjmp, wide strings, uuid and the small
 * BSD helpers. Declarations are written out so it builds with clang + ld64.lld and no SDK. */
typedef unsigned long size_t;
typedef long ssize_t;
typedef unsigned int wint_t;
typedef int wchar_t;

int printf(const char *, ...);
int puts(const char *);
void *malloc(size_t);
void free(void *);
int mkdir(const char *, int);
int open(const char *, int, ...);
long write(int, const void *, size_t);
long read(int, void *, size_t);
int close(int);
int regcomp(void *, const char *, int);
int regexec(const void *, const char *, size_t, void *, int);
void regfree(void *);

#define REG_EXTENDED 1

typedef long regoff_t;
typedef struct { regoff_t rm_so, rm_eo; } regmatch_t;

struct utsname { char sysname[256], nodename[256], release[256], version[256], machine[256]; };
int uname(struct utsname *);

void strmode(unsigned int mode, char *buf);
int humanize_number(char *buf, size_t len, long long number, const char *suffix, int scale, int flags);
char *getbsize(int *headerlen, long *blocksize);
int getpwnam(const char *);

struct jmpbuf { long b[40]; };
int setjmp(struct jmpbuf *);
void longjmp(struct jmpbuf *, int);

wchar_t *wcsdup(const wchar_t *);
wchar_t *wcsstr(const wchar_t *, const wchar_t *);

typedef unsigned char uuid_t[16];
typedef struct { size_t gl_pathc; char **gl_pathv; size_t gl_offs; int gl_flags; } glob_t;
int glob(const char *, int, int (*)(const char *, int), glob_t *);
void globfree(glob_t *);
typedef struct { size_t we_wordc; char **we_wordv; size_t we_offs; } wordexp_t;
int wordexp(const char *, wordexp_t *, int);
void wordfree(wordexp_t *);
char *fflagstostr(unsigned int flags);
int strtofflags(char **stringp, unsigned int *setp, unsigned int *clrp);
typedef struct { unsigned int count[2], hash[8], wbuf[16]; } sha256_ctx;
int CC_SHA256_Init(sha256_ctx *);
int CC_SHA256_Update(sha256_ctx *, const void *, unsigned);
int CC_SHA256_Final(unsigned char *, sha256_ctx *);
typedef struct { unsigned int A, B, C, D, Nl, Nh, data[16]; int num; } md5_ctx;
int CC_MD5_Init(md5_ctx *);
int CC_MD5_Update(md5_ctx *, const void *, unsigned);
int CC_MD5_Final(unsigned char *, md5_ctx *);
typedef struct { unsigned int h0, h1, h2, h3, h4, Nl, Nh, data[16], num; } sha1_ctx;
int CC_SHA1_Init(sha1_ctx *);
int CC_SHA1_Update(sha1_ctx *, const void *, unsigned);
int CC_SHA1_Final(unsigned char *, sha1_ctx *);
int uuid_parse(const char *, uuid_t);
char *uuid_unparse_upper(const uuid_t, char *);

double exp(double);
double log(double);
double pow(double, double);
double sin(double);
double cos(double);
double atan2(double, double);

/* fts (Darwin ABI). */
typedef struct _ftsent {
    struct _ftsent *fts_cycle, *fts_parent, *fts_link;
    long fts_number;
    void *fts_pointer;
    char *fts_accpath, *fts_path;
    int fts_errno, fts_symfd;
    unsigned short fts_pathlen, fts_namelen;
    unsigned long long fts_ino;
    unsigned int fts_dev;
    unsigned short fts_nlink;
    short fts_level, fts_info, fts_flags, fts_instr;
    void *fts_statp;
    char fts_name[1];
} FTSENT;
typedef struct FTS FTS;
FTS *fts_open(char *const *, int, int (*)(const FTSENT **, const FTSENT **));
FTSENT *fts_read(FTS *);
int fts_close(FTS *);
#define FTS_PHYSICAL 0x010
#define FTS_D 1
#define FTS_DP 6
#define FTS_F 8

static int feq(double a, double b) {
    double d = a - b;
    if (d < 0) d = -d;
    return d < 1e-9;
}

int main(void) {
    char line[256];

    struct utsname u;
    int ur = uname(&u);
    printf("compat: uname=%d %s/%s/%s\n", ur, u.sysname, u.nodename, u.machine);

    char mbuf[32];
    strmode(0100644, mbuf);
    char hbuf[32];
    int hn = humanize_number(hbuf, sizeof hbuf, 1234567, "B", 1000, 0);
    int hdr = 0;
    long blk = 0;
    getbsize(&hdr, &blk);
    printf("compat: strmode=[%s] humanize=%d/%s bsize=%ld\n", mbuf, hn, hbuf, blk);

    mkdir("/tmp/ftstree", 0755);
    mkdir("/tmp/ftstree/sub", 0755);
    int fd = open("/tmp/ftstree/a.txt", 0x201, 0644);
    if (fd >= 0) { write(fd, "hello\n", 6); close(fd); }
    fd = open("/tmp/ftstree/sub/b.txt", 0x201, 0644);
    if (fd >= 0) { write(fd, "bye\n", 4); close(fd); }
    char *paths[2] = {"/tmp/ftstree", 0};
    FTS *fts = fts_open(paths, FTS_PHYSICAL, 0);
    int files = 0, dirs = 0, posts = 0, saw_a = 0, saw_sub = 0;
    if (fts) {
        FTSENT *e;
        while ((e = fts_read(fts)) != 0) {
            if (e->fts_info == FTS_F) files++;
            else if (e->fts_info == FTS_D) dirs++;
            else if (e->fts_info == FTS_DP) posts++;
            if (e->fts_name[0] == 'a' && e->fts_name[1] == '.') saw_a = 1;
            if (e->fts_name[0] == 's' && e->fts_name[1] == 'u') saw_sub = 1;
        }
        fts_close(fts);
    }
    printf("compat: fts files=%d dirs=%d posts=%d a=%d sub=%d\n", files, dirs, posts, saw_a, saw_sub);

    struct { long opaque[4]; } re;
    regmatch_t m[2];
    int rc = regcomp(&re, "(ab|cd)+e", REG_EXTENDED);
    int rx = rc == 0 ? regexec(&re, "xxabcdabcde", 2, m, 0) : -1;
    printf("compat: regex rc=%d rx=%d span=%ld,%ld\n", rc, rx, (long)m[0].rm_so, (long)m[0].rm_eo);
    regfree(&re);
    rc = regcomp(&re, "[[:digit:]]+", REG_EXTENDED);
    rx = rc == 0 ? regexec(&re, "ab123c", 2, m, 0) : -1;
    printf("compat: digits rc=%d rx=%d span=%ld,%ld\n", rc, rx, (long)m[0].rm_so, (long)m[0].rm_eo);
    regfree(&re);

    double e = exp(1.0), l = log(2.718281828459045), p = pow(2.0, 10.0), s = sin(3.141592653589793 / 2.0), c = cos(3.141592653589793);
    double a = atan2(1.0, -1.0);
    printf("compat: math e=%d l=%d p=%d s=%d c=%d a=%d\n", feq(e, 2.718281828459045), feq(l, 1.0), feq(p, 1024.0), feq(s, 1.0), feq(c, -1.0), feq(a, 2.356194490192345));

    struct jmpbuf jb;
    int jv = setjmp(&jb);
    if (jv == 0) longjmp(&jb, 7);
    printf("compat: jmp=%d\n", jv);

    wchar_t *w = wcsdup((const wchar_t *)L"hello world");
    wchar_t *hit = wcsstr(w, (const wchar_t *)L"world");
    printf("compat: wcs=%d off=%d\n", w != 0, hit ? (int)(hit - w) : -1);
    free(w);

    uuid_t uu;
    char us[40];
    int up = uuid_parse("12345678-1234-5678-9abc-def012345678", uu);
    uuid_unparse_upper(uu, us);
    printf("compat: uuid=%d %s\n", up, us);

    glob_t g;
    int gr = glob("/tmp/ftstree/*", 0, 0, &g);
    printf("compat: glob rc=%d n=%lu has_a=%d\n", gr, (unsigned long)g.gl_pathc,
           gr == 0 && g.gl_pathc >= 1 ? 1 : 0);
    if (gr == 0) globfree(&g);

    wordexp_t we;
    we.we_wordc = 0; we.we_wordv = 0; we.we_offs = 0;
    int wr = wordexp("one 'two words' three", &we, 0);
    printf("compat: wordexp rc=%d n=%lu second=%s\n", wr, (unsigned long)we.we_wordc,
           wr == 0 && we.we_wordc == 3 ? we.we_wordv[1] : "?");
    if (wr == 0) wordfree(&we);

    unsigned char md[32];
    sha256_ctx sc;
    CC_SHA256_Init(&sc);
    CC_SHA256_Update(&sc, "abc", 3);
    CC_SHA256_Final(md, &sc);
    printf("compat: sha256=");
    for (int i = 0; i < 32; i++) printf("%02x", md[i]);
    printf("\n");

    md5_ctx mc;
    CC_MD5_Init(&mc);
    CC_MD5_Update(&mc, "abc", 3);
    CC_MD5_Final(md, &mc);
    printf("compat: md5=");
    for (int i = 0; i < 16; i++) printf("%02x", md[i]);
    printf("\n");

    sha1_ctx s1;
    CC_SHA1_Init(&s1);
    CC_SHA1_Update(&s1, "abc", 3);
    CC_SHA1_Final(md, &s1);
    printf("compat: sha1=");
    for (int i = 0; i < 20; i++) printf("%02x", md[i]);
    printf("\n");

    char *fl = fflagstostr(0x2 | 0x20);
    unsigned int set = 0, clr = 0;
    char *fp = (char *)"uchg,nohidden";
    int fr = strtofflags(&fp, &set, &clr);
    printf("compat: flags str=%s parse=%d set=%x clr=%x\n", fl, fr, set, clr);
    free(fl);

    (void)getpwnam;
    printf("compat: done\n");
    return 0;
}
