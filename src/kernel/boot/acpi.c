/* Minimal ACPI table reader: RSDP -> (X)RSDT -> MADT, for processor enumeration. Everything is validated
 * (signature, checksum, length bounds) because firmware tables are not trusted input. */
#include "kernel.h"

struct sdt { char sig[4]; uint32_t length; uint8_t rev, checksum; char oem[6], oemtab[8]; uint32_t oemrev, creator, creatorrev; };

static uint8_t sum8(const void *p, size_t n) { const uint8_t *b = p; uint8_t s = 0; while (n--) s = (uint8_t)(s + *b++); return s; }
static int sig_is(const char *s, const char *w) { return s[0] == w[0] && s[1] == w[1] && s[2] == w[2] && s[3] == w[3]; }

static const struct sdt *checked_sdt(uint64_t phys)
{
    if (!phys || phys >= 0x100000000ull) return 0;          /* only the identity-mapped window is reachable */
    const struct sdt *t = (const struct sdt *)(uintptr_t)phys;
    if (t->length < sizeof *t || t->length > 1u << 20 || sum8(t, t->length) != 0) return 0;
    return t;
}

static uint64_t g_rsdp;

/* The table with signature `want` from the (X)RSDT, or 0. */
static const struct sdt *find_table(uint64_t rsdp_phys, const char *want)
{
    if (!rsdp_phys) return 0;
    const uint8_t *r = (const uint8_t *)(uintptr_t)rsdp_phys;
    if (r[0] != 'R' || r[1] != 'S' || sum8(r, 20) != 0) return 0;
    int xsdt = r[15] >= 2 && sum8(r, 36) == 0;
    const struct sdt *rt = checked_sdt(xsdt ? *(const uint64_t *)(r + 24) : *(const uint32_t *)(r + 16));
    if (!rt) return 0;
    size_t esz = xsdt ? 8 : 4, n = (rt->length - sizeof *rt) / esz;
    const uint8_t *ent = (const uint8_t *)rt + sizeof *rt;
    for (size_t i = 0; i < n; i++) {
        const struct sdt *t = checked_sdt(xsdt ? ((const uint64_t *)ent)[i] : ((const uint32_t *)ent)[i]);
        if (t && sig_is(t->sig, want)) return t;
    }
    return 0;
}

/* AML integer at p (BytePrefix 0x0A n, or the constants Zero/One); -1 if it is something else. */
static int aml_small_int(const uint8_t *p, const uint8_t *end, const uint8_t **next)
{
    if (p < end && (*p == 0 || *p == 1)) { *next = p + 1; return *p; }
    if (p + 1 < end && *p == 0x0a) { *next = p + 2; return p[1]; }
    return -1;
}

int acpi_poweroff(void)
{
    const struct sdt *f = find_table(g_rsdp, "FACP");
    if (!f || f->length < 76) return -1;
    const uint8_t *fb = (const uint8_t *)f;
    uint32_t smi_cmd = *(const uint32_t *)(fb + 48), pm1a = *(const uint32_t *)(fb + 64), pm1b = *(const uint32_t *)(fb + 68);
    uint8_t enable = fb[52];
    uint64_t dsdt_phys = f->length >= 148 && *(const uint64_t *)(fb + 140) ? *(const uint64_t *)(fb + 140) : *(const uint32_t *)(fb + 40);
    const struct sdt *d = checked_sdt(dsdt_phys);
    if (!d || !pm1a || pm1a > 0xffff) return -1;
    /* \_S5_ is Name(_S5_, Package(){SLP_TYPa, SLP_TYPb, ...}): 08 '_S5_' 12 PkgLength NumElements ... */
    const uint8_t *p = (const uint8_t *)d + sizeof *d, *end = (const uint8_t *)d + d->length;
    int typa = -1, typb = 0;
    for (; p + 8 < end; p++) {
        if (!(p[0] == '_' && p[1] == 'S' && p[2] == '5' && p[3] == '_')) continue;
        if (!(p[-1] == 0x08 || (p[-2] == 0x08 && p[-1] == '\\')) || p[4] != 0x12) continue;
        const uint8_t *q = p + 5;
        q += 1 + (*q >> 6);                                  /* PkgLength: 1..4 bytes */
        q += 1;                                              /* NumElements */
        typa = aml_small_int(q, end, &q);
        if (typa >= 0) typb = aml_small_int(q, end, &q);
        break;
    }
    if (typa < 0) return -1;
    if (smi_cmd && enable && !(inw((uint16_t)pm1a) & 1)) {   /* SCI_EN clear: switch the chipset to ACPI mode first */
        outb((uint16_t)smi_cmd, enable);
        for (int i = 0; i < 3000000 && !(inw((uint16_t)pm1a) & 1); i++) __asm__ volatile("pause");
    }
    outw((uint16_t)pm1a, (uint16_t)((typa & 7) << 10 | 1 << 13));          /* SLP_TYP | SLP_EN */
    if (pm1b && pm1b <= 0xffff) outw((uint16_t)pm1b, (uint16_t)(((typb < 0 ? 0 : typb) & 7) << 10 | 1 << 13));
    return -1;                                               /* still running: the firmware ignored it */
}

int acpi_parse_madt(uint64_t rsdp_phys, struct acpi_cpus *out)
{
    g_rsdp = rsdp_phys;
    out->count = 0; out->lapic_phys = 0xfee00000; out->ok = 0;
    if (!rsdp_phys) return -1;
    const uint8_t *r = (const uint8_t *)(uintptr_t)rsdp_phys;
    if (r[0] != 'R' || r[1] != 'S' || sum8(r, 20) != 0) return -1;
    int xsdt = r[15] >= 2 && sum8(r, 36) == 0;
    uint64_t root = xsdt ? *(const uint64_t *)(r + 24) : *(const uint32_t *)(r + 16);
    const struct sdt *rt = checked_sdt(root);
    if (!rt) return -1;
    size_t esz = xsdt ? 8 : 4, n = (rt->length - sizeof *rt) / esz;
    const uint8_t *ent = (const uint8_t *)rt + sizeof *rt;
    for (size_t i = 0; i < n; i++) {
        uint64_t a = xsdt ? ((const uint64_t *)ent)[i] : ((const uint32_t *)ent)[i];
        const struct sdt *t = checked_sdt(a);
        if (!t || !sig_is(t->sig, "APIC") || t->length < sizeof *t + 8) continue;
        const uint8_t *p = (const uint8_t *)t + sizeof *t;
        const uint8_t *end = (const uint8_t *)t + t->length;
        out->lapic_phys = *(const uint32_t *)p;
        for (p += 8; p + 2 <= end && p[1] >= 2 && p + p[1] <= end; p += p[1]) {
            if (p[0] == 0 && p[1] >= 8) {                    /* processor local APIC */
                uint32_t flags = *(const uint32_t *)(p + 4);
                if ((flags & 3) && out->count < ACPI_MAX_CPUS) out->apic_id[out->count++] = p[3];
            } else if (p[0] == 5 && p[1] >= 12) {            /* local APIC address override */
                out->lapic_phys = *(const uint64_t *)(p + 4);
            }
        }
        out->ok = 1;
        return 0;
    }
    return -1;
}
