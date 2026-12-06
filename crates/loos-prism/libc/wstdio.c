/* fgetwln/fwprintf: the wide stdio entry points. The runtime's FILE is byte-oriented, so these
 * convert between the four-byte Darwin wchar_t and UTF-8 and use the ordinary byte stdio. */
#include "prism.h"

int fgetc(FILE *);
int vfprintf(FILE *, const char *, va_list);

/* Darwin wchar_t is a 32-bit code point. */
static int encode(int cp, char *out) {
    if (cp < 0x80) { out[0] = (char)cp; return 1; }
    if (cp < 0x800) { out[0] = (char)(0xc0 | (cp >> 6)); out[1] = (char)(0x80 | (cp & 63)); return 2; }
    if (cp < 0x10000) { out[0] = (char)(0xe0 | (cp >> 12)); out[1] = (char)(0x80 | ((cp >> 6) & 63)); out[2] = (char)(0x80 | (cp & 63)); return 3; }
    out[0] = (char)(0xf0 | (cp >> 18)); out[1] = (char)(0x80 | ((cp >> 12) & 63));
    out[2] = (char)(0x80 | ((cp >> 6) & 63)); out[3] = (char)(0x80 | (cp & 63));
    return 4;
}

static int *line_buf;
static size_t line_cap;

int *fgetwln(FILE *fp, unsigned long *lenp) {
    if (!fp) return 0;
    if (!line_buf) {
        line_cap = 256;
        line_buf = malloc(line_cap * 4);
        if (!line_buf) return 0;
    }
    size_t n = 0;
    int c;
    int any = 0;
    while ((c = fgetc(fp)) != EOF) {
        any = 1;
        if (n + 1 >= line_cap) {
            size_t cap = line_cap * 2;
            int *nb = realloc(line_buf, cap * 4);
            if (!nb) return 0;
            line_buf = nb;
            line_cap = cap;
        }
        line_buf[n++] = c;
        if (c == '\n') break;
    }
    if (!any) return 0;
    line_buf[n] = 0;
    if (lenp) *lenp = n;
    return line_buf;
}

int vfwprintf(FILE *fp, const int *fmt, va_list ap) {
    size_t n = 0;
    while (fmt[n]) n++;
    char *utf8 = malloc(n * 4 + 1);
    if (!utf8) return -1;
    size_t o = 0;
    for (size_t i = 0; i < n; i++) o += (size_t)encode(fmt[i], utf8 + o);
    utf8[o] = 0;
    int r = vfprintf(fp, utf8, ap);
    free(utf8);
    return r;
}

int fwprintf(FILE *fp, const int *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int r = vfwprintf(fp, fmt, ap);
    va_end(ap);
    return r;
}
