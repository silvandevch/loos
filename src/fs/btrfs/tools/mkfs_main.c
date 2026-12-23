/* mkfs-loos <image> <uuid as 32 hex digits>: formats an image file (made to size before) as the installer formats the
 * system volume. Host tool for tests and boot/run-desktop.sh; loos.data=<uuid> makes the kernel use the volume. */
#include "btrfs.h"
#include <stdio.h>
#include <string.h>
#include <time.h>

static int put(void *f, uint64_t at, const void *d, size_t n) { return fseeko(f, (off_t)at, SEEK_SET) || fwrite(d, 1, n, f) != n; }

int main(int argc, char **argv)
{
    struct loos_btrfs_mkfs_params p;
    memset(&p, 0, sizeof p);
    if (argc != 3 || strlen(argv[2]) != 32) { fprintf(stderr, "usage: %s <image> <32 hex digits>\n", argv[0]); return 2; }
    for (int i = 0; i < 16; i++) {
        unsigned v;
        if (sscanf(argv[2] + 2 * i, "%2x", &v) != 1) { fprintf(stderr, "%s: bad uuid\n", argv[0]); return 2; }
        p.fsid[i] = (uint8_t)v;                              /* the other ids only have to differ from it */
        p.dev_uuid[i] = (uint8_t)(v ^ 0x11); p.chunk_tree_uuid[i] = (uint8_t)(v ^ 0x22); p.subvol_uuid[i] = (uint8_t)(v ^ 0x44);
    }
    FILE *f = fopen(argv[1], "r+b");
    if (!f || fseeko(f, 0, SEEK_END)) { perror(argv[1]); return 1; }
    p.device_bytes = (uint64_t)ftello(f); p.label = "LoOS"; p.unix_time = (uint64_t)time(0);
    int rc = loos_btrfs_mkfs(&p, put, f);
    if (fclose(f) || rc) { fprintf(stderr, "%s: cannot format %s (%d)\n", argv[0], argv[1], rc); return 1; }
    return 0;
}
