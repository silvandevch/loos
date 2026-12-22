/* Installed apps across restarts: a snapshot of what the compat file system gained since boot.
 * Region: sector 0 "LOOSAPPS", then two slots of equal size. Slot: one header sector (magic, sequence number,
 * length, checksum) followed by the data. The header is written last, so it only ever describes whole data. */
#include "kernel.h"
#include <string.h>

const uint8_t PERSIST_GPT_TYPE[16] = { 0x53, 0x4f, 0x6f, 0x4c, 0x70, 0x41, 0x73, 0x70, 0x80, 0x00, 0x4c, 0x6f, 0x4f, 0x53, 0x00, 0x01 };
#define RUN 128u                               /* sectors per transfer */
#define FIRST_SLOT 8u

struct head { char magic[8]; uint64_t seq, len, sum; };

static struct blkdev *dev;
static uint64_t base, slot_sectors;
static uint8_t buf[RUN * 512] __attribute__((aligned(4096)));
static struct { uint64_t lba, len, done, sum, seq; int slot; uint32_t fill; } w;

static uint64_t fnv(uint64_t h, const uint8_t *p, uint64_t n) { for (uint64_t i = 0; i < n; i++) h = (h ^ p[i]) * 0x100000001b3ull; return h; }
#define FNV_START 0xcbf29ce484222325ull
static uint32_t le32(const uint8_t *p) { return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24; }
static uint64_t le64(const uint8_t *p) { return le32(p) | (uint64_t)le32(p + 4) << 32; }

static int try_region(struct blkdev *d, uint64_t first, uint64_t sectors)
{
    static uint8_t sec[512] __attribute__((aligned(512)));
    if (sectors < 2048 || first + sectors > d->sectors || d->read(d, first, 1, sec) != 0 || memcmp(sec, "LOOSAPPS", 8) != 0) return 0;
    dev = d; base = first; slot_sectors = (sectors - FIRST_SLOT) / 2;
    return 1;
}

static int find(void)
{
    static uint8_t sec[512] __attribute__((aligned(512))), ents[512] __attribute__((aligned(512)));
    if (dev) return 1;
    for (int i = 0; i < blk_count(); i++) {
        struct blkdev *d = blk_get(i);
        if (!d->sector_size_ok || try_region(d, 0, d->sectors)) { if (dev) return 1; continue; }
        if (d->read(d, 0, 1, sec) != 0 || sec[510] != 0x55 || sec[511] != 0xaa) continue;
        for (int p = 0; p < 4; p++) {
            const uint8_t *e = sec + 446 + 16 * p;
            if (e[4] == PERSIST_MBR_TYPE && try_region(d, le32(e + 8), le32(e + 12))) return 1;
        }
        if (d->read(d, 1, 1, sec) != 0 || memcmp(sec, "EFI PART", 8) != 0) continue;
        uint64_t table = le64(sec + 72); uint32_t n = le32(sec + 80), sz = le32(sec + 84);
        if (sz < 128 || sz > 512 || n > 128) continue;
        for (uint32_t k = 0; k < n; k++) {
            uint64_t off = (uint64_t)k * sz;
            if (d->read(d, table + off / 512, 1, ents) != 0) break;
            const uint8_t *e = ents + off % 512;
            if (memcmp(e, PERSIST_GPT_TYPE, 16) == 0 && try_region(d, le64(e + 32), le64(e + 40) - le64(e + 32) + 1)) return 1;
        }
    }
    return 0;
}

static uint64_t slot_lba(int s) { return base + FIRST_SLOT + (uint64_t)s * slot_sectors; }

static int read_head(int s, struct head *h)
{
    static uint8_t sec[512] __attribute__((aligned(512)));
    if (dev->read(dev, slot_lba(s), 1, sec) != 0) return 0;
    memcpy(h, sec, sizeof *h);
    return memcmp(h->magic, "LSNAP001", 8) == 0 && h->len > 0 && h->len <= (slot_sectors - 1) * 512;
}

/* The newest slot with a header, skipping `not` (one already found damaged); -1 none. */
static int newest(struct head *out, int not_slot)
{
    int best = -1; struct head h;
    for (int s = 0; s < 2; s++) if (s != not_slot && read_head(s, &h) && (best < 0 || h.seq > out->seq)) { best = s; *out = h; }
    return best;
}

static int read_slot(int s, uint8_t *out, uint64_t len)
{
    uint64_t lba = slot_lba(s) + 1;
    for (uint64_t done = 0; done < len; done += sizeof buf, lba += RUN) {
        uint64_t n = len - done < sizeof buf ? len - done : sizeof buf;
        if (dev->read(dev, lba, (uint32_t)((n + 511) / 512), buf) != 0) return -1;
        memcpy(out + done, buf, n);
    }
    return 0;
}

static int good_slot = -1;

/* Picks the newest snapshot whose checksum holds. */
static int verified(struct head *h)
{
    int bad = -1;
    for (int tries = 0; tries < 2; tries++) {
        int s = newest(h, bad);
        if (s < 0) return -1;
        uint64_t sum = FNV_START, lba = slot_lba(s) + 1, done = 0;
        for (; done < h->len; lba += RUN) {
            uint64_t n = h->len - done < sizeof buf ? h->len - done : sizeof buf;
            if (dev->read(dev, lba, (uint32_t)((n + 511) / 512), buf) != 0) break;
            sum = fnv(sum, buf, n); done += n;
        }
        if (done >= h->len && sum == h->sum) return s;
        serial_puts("persist: a damaged snapshot was skipped\n");
        bad = s;
    }
    return -1;
}

uint64_t persist_size(void)
{
    struct head h;
    if (!find() || (good_slot = verified(&h)) < 0) return 0;
    return h.len;
}

int persist_load(uint8_t *out, uint64_t len) { return good_slot < 0 ? -1 : read_slot(good_slot, out, len); }

int persist_begin(uint64_t len)
{
    struct head h;
    if (!find()) return -1;
    if (len == 0 || len > (slot_sectors - 1) * 512) return -2;
    int s = good_slot >= 0 && read_head(good_slot, &h) ? good_slot : newest(&h, -1);
    w.seq = s < 0 ? 1 : h.seq + 1; w.slot = s == 0; w.lba = slot_lba(w.slot) + 1;
    w.len = len; w.done = 0; w.fill = 0; w.sum = FNV_START;
    memset(buf, 0, 512);                        /* the old header goes first: a torn write leaves no half slot */
    return dev->write(dev, slot_lba(w.slot), 1, buf) == 0 ? 0 : -1;
}

static int flush(void)
{
    if (!w.fill) return 0;
    memset(buf + w.fill, 0, (512 - w.fill % 512) % 512);
    uint32_t n = (w.fill + 511) / 512;
    if (dev->write(dev, w.lba, n, buf) != 0) return -1;
    w.lba += n; w.fill = 0;
    return 0;
}

int persist_push(const uint8_t *data, uint64_t len)
{
    if (len > w.len - w.done) return -1;
    w.sum = fnv(w.sum, data, len); w.done += len;
    while (len) {
        uint64_t n = sizeof buf - w.fill < len ? sizeof buf - w.fill : len;
        memcpy(buf + w.fill, data, n); w.fill += (uint32_t)n; data += n; len -= n;
        if (w.fill == sizeof buf && flush()) return -1;
    }
    return 0;
}

int persist_commit(void)
{
    if (w.done != w.len || flush()) return -1;
    struct head h = { "", w.seq, w.len, w.sum };
    memcpy(h.magic, "LSNAP001", 8);
    memset(buf, 0, 512); memcpy(buf, &h, sizeof h);
    if (dev->write(dev, slot_lba(w.slot), 1, buf) != 0) return -1;
    good_slot = w.slot;
    return 0;
}

int persist_format(struct blkdev *d, uint64_t first, uint64_t sectors)
{
    uint64_t half = (sectors - FIRST_SLOT) / 2;
    memset(buf, 0, 512);
    if (d->write(d, first + FIRST_SLOT, 1, buf) != 0 || d->write(d, first + FIRST_SLOT + half, 1, buf) != 0) return -1;
    memcpy(buf, "LOOSAPPS", 8);
    return d->write(d, first, 1, buf);
}
