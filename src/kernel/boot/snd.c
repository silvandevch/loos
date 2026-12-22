/* Sound: finds an Intel HD Audio controller on PCI and hands it to the Rust driver (crates/loos-drivers/src/hda.rs via
 * crates/kffi/src/sound.rs). Polled: the desktop loop calls snd_poll() every frame. */
#include "kernel.h"
#include <stdio.h>
#include <string.h>
#include <stdbool.h>

extern int32_t loos_snd_attach(uint64_t mmio, void *dma, uint64_t phys, uint64_t len);
extern bool loos_snd_info(uint32_t *out);
extern void loos_snd_poll(void);
extern void loos_snd_volume(int32_t pct, bool muted);
extern void loos_snd_tone(uint32_t hz, uint32_t ms, uint32_t level);
extern void loos_snd_chime(void);
extern uint64_t loos_snd_stats(uint32_t *pos);

#define SND_ARENA 0x11000u                       /* loos_drivers::hda::ARENA_BYTES */

static int present;
static char name[48];

int snd_probe(void)
{
    static struct pci_dev devs[128];
    int n = pci_scan(devs, 128);
    for (int i = 0; i < n && !present; i++) {
        if (devs[i].class_code != 0x04 || devs[i].subclass != 0x03) continue;      /* multimedia: HD Audio */
        uint64_t size = 0, bar = pci_bar(&devs[i], 0, &size);
        if (!bar || !size) continue;
        if (vm_map_mmio(bar, size < 0x4000 ? 0x4000 : size) != 0) continue;
        pci_enable(&devs[i]);
        void *dma = kalloc(SND_ARENA, 4096);
        if (!dma) continue;
        memset(dma, 0, SND_ARENA);
        int32_t rc = loos_snd_attach(bar, dma, (uint64_t)(uintptr_t)dma, SND_ARENA);
        if (rc != 0) { serial_puts("snd: HD Audio controller found, no usable output ("); serial_dec((uint64_t)-rc); serial_puts(")\n"); kfree(dma); continue; }
        uint32_t info[4];
        loos_snd_info(info);
        static const char *kind[] = { "Line out", "Speakers", "Headphones" };
        snprintf(name, sizeof name, "%s (HD Audio %04x:%04x)", info[3] < 3 ? kind[info[3]] : "Output", info[0] >> 16, info[0] & 0xffff);
        serial_puts("snd: "); serial_puts(name); serial_puts(", pin "); serial_dec(info[1]); serial_puts(" <- DAC "); serial_dec(info[2]); serial_puts("\n");
        present = 1;
    }
    return present;
}

int snd_present(void) { return present; }
const char *snd_name(void) { return name; }
void snd_poll(void) { if (present) loos_snd_poll(); }
void snd_volume(int pct, int muted) { loos_snd_volume(pct, muted != 0); }
void snd_chime(void) { loos_snd_chime(); }

/* loos.soundtest: a 440 Hz tone for a second at full volume, then the frames played and the DMA position on the log */
void snd_selftest(void)
{
    if (!present) { serial_puts("snd: test: no sound card\n"); return; }
    loos_snd_volume(100, false);
    loos_snd_tone(440, 1000, 80);
    uint32_t start = time_ms(), pos0 = 0, pos = 0;
    loos_snd_stats(&pos0);
    while (time_ms() - start < 1300) loos_snd_poll();
    uint64_t played = loos_snd_stats(&pos);
    serial_puts("snd: test: "); serial_dec(played); serial_puts(" frames of tone played, ring position ");
    serial_dec(pos0); serial_puts(" -> "); serial_dec(pos); serial_puts("\n");
    loos_snd_volume(50, false);
}
