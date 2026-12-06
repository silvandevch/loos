/* wordexp(3) without shell expansion: split a command line into words, honouring single and
 * double quotes and backslash. `less`/`more` use it to split PAGER; command substitution and
 * variables are deliberately not evaluated. */
#include "prism.h"

typedef struct {
    size_t we_wordc;
    char **we_wordv;
    size_t we_offs;
} wordexp_t;

#define WRDE_NOSPACE 1
#define WRDE_SYNTAX 4

static int push(wordexp_t *p, char *word) {
    size_t n = p->we_wordc;
    char **v = realloc(p->we_wordv, (p->we_offs + n + 2) * sizeof(char *));
    if (!v) return -1;
    p->we_wordv = v;
    v[p->we_offs + n] = word;
    v[p->we_offs + n + 1] = 0;
    p->we_wordc = n + 1;
    return 0;
}

int wordexp(const char *words, wordexp_t *p, int flags) {
    (void)flags;
    if (!words || !p) return WRDE_SYNTAX;
    size_t offs = (flags & 0x2) ? p->we_offs : 0;
    char **v = calloc(offs + 1, sizeof(char *));
    if (!v) return WRDE_NOSPACE;
    p->we_wordv = v;
    p->we_wordc = 0;
    p->we_offs = offs;
    const char *s = words;
    char buf[4096];
    while (*s) {
        while (*s == ' ' || *s == '\t' || *s == '\n') s++;
        if (!*s) break;
        size_t n = 0;
        int quote = 0;
        while (*s && (quote || (*s != ' ' && *s != '\t' && *s != '\n'))) {
            char c = *s++;
            if (c == '\\' && *s) {
                c = *s++;
            } else if (c == '\'' && quote != '"') {
                quote = quote ? 0 : '\'';
                continue;
            } else if (c == '"' && quote != '\'') {
                quote = quote ? 0 : '"';
                continue;
            }
            if (n + 1 < sizeof buf) buf[n++] = c;
        }
        if (quote) {
            for (size_t i = 0; i < p->we_wordc; i++) free(p->we_wordv[p->we_offs + i]);
            free(p->we_wordv);
            p->we_wordv = 0;
            p->we_wordc = 0;
            return WRDE_SYNTAX;
        }
        buf[n] = 0;
        char *w = malloc(n + 1);
        if (!w) return WRDE_NOSPACE;
        memcpy(w, buf, n + 1);
        if (push(p, w) < 0) { free(w); return WRDE_NOSPACE; }
    }
    return 0;
}

void wordfree(wordexp_t *p) {
    if (!p || !p->we_wordv) return;
    for (size_t i = 0; i < p->we_wordc; i++) free(p->we_wordv[p->we_offs + i]);
    free(p->we_wordv);
    p->we_wordv = 0;
    p->we_wordc = 0;
}
