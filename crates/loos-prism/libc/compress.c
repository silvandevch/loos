/* Compressed-input entry points. LoOS has no zlib/bzip2/liblzma yet, so every open fails the way
 * the libraries fail on an unsupported stream. Tools that only use these for `-z`/`-j`/`--lzma`
 * still start and handle ordinary files. */
#include "prism.h"

typedef struct gzFile_s *gzFile;

gzFile gzopen(const char *path, const char *mode) { (void)path; (void)mode; return 0; }
gzFile gzdopen(int fd, const char *mode) { (void)fd; (void)mode; return 0; }
int gzread(gzFile f, void *buf, unsigned len) { (void)f; (void)buf; (void)len; return -1; }
int gzwrite(gzFile f, const void *buf, unsigned len) { (void)f; (void)buf; (void)len; return -1; }
int gzclose(gzFile f) { (void)f; return -1; }
int gzflush(gzFile f, int flush) { (void)f; (void)flush; return -1; }
long gzseek(gzFile f, long off, int whence) { (void)f; (void)off; (void)whence; return -1; }
int gzeof(gzFile f) { (void)f; return 1; }
int gzrewind(gzFile f) { (void)f; return -1; }
int gzungetc(int c, gzFile f) { (void)c; (void)f; return -1; }
void gzclearerr(gzFile f) { (void)f; }
char *gzgets(gzFile f, char *buf, int n) { (void)f; (void)buf; (void)n; return 0; }
int gzputs(gzFile f, const char *s) { (void)f; (void)s; return -1; }
const char *gzerror(gzFile f, int *errnum) { (void)f; if (errnum) *errnum = -1; return "compressed input is not supported by LoOS yet"; }

typedef struct BZFILE BZFILE;
void *BZ2_bzReadOpen(int *bzerror, FILE *f, int verbosity, int small, void *unused, int n) {
    (void)f; (void)verbosity; (void)small; (void)unused; (void)n;
    if (bzerror) *bzerror = 1;
    return 0;
}
int BZ2_bzRead(int *bzerror, BZFILE *b, void *buf, int len) {
    (void)b; (void)buf; (void)len;
    if (bzerror) *bzerror = 1;
    return 0;
}
void BZ2_bzReadClose(int *bzerror, BZFILE *b) { (void)b; if (bzerror) *bzerror = 0; }
void BZ2_bzReadGetUnused(int *bzerror, BZFILE *b, void **unused, int *nunused) {
    (void)b;
    if (bzerror) *bzerror = 0;
    if (unused) *unused = 0;
    if (nunused) *nunused = 0;
}
void *BZ2_bzdopen(int fd, const char *mode) { (void)fd; (void)mode; return 0; }
int BZ2_bzclose(BZFILE *b) { (void)b; return -1; }

int lzma_stream_decoder(void *strm, unsigned long long memlimit, unsigned flags) { (void)strm; (void)memlimit; (void)flags; return 11; }
int lzma_alone_decoder(void *strm, unsigned long long memlimit) { (void)strm; (void)memlimit; return 11; }
int lzma_auto_decoder(void *strm, unsigned long long memlimit, unsigned flags) { (void)strm; (void)memlimit; (void)flags; return 11; }
int lzma_code(void *strm, int action) { (void)strm; (void)action; return 11; }
void lzma_end(void *strm) { (void)strm; }
