/*
 * Real clang-built Linux platform-driver fixture for loos-kmod tests.
 * Regenerate with tools/build_driver_fixtures.sh.
 * probe() fetches the MEM resource, ioremaps it (devm), checks the 'LOOS'
 * magic the host poked into the aperture, and bumps BAR[1]; remove()
 * stamps BAR[2]. Subset layouts mirror the host documentation:
 * platform_driver { probe@0, remove@8, name@16, id_table@24 },
 * platform_device { name@0, id@8, resource@16, num_resources@24 },
 * resource (32 B) { start@0, end@8, flags@16, name@24 }.
 */
typedef unsigned long size_t;
extern int printk(const char *fmt, ...);

struct resource {
  unsigned long start;
  unsigned long end;
  unsigned long flags;
  const char *name;
};
struct platform_device {
  const char *name;
  int id;
  struct resource *resource;
  unsigned int num_resources;
  char _pad[224];
};
struct platform_driver {
  int (*probe)(struct platform_device *);
  int (*remove)(struct platform_device *);
  const char *name;
  const void *id_table;
};
#define IORESOURCE_MEM 0x200
extern int __platform_driver_register(struct platform_driver *, void *);
extern void platform_driver_unregister(struct platform_driver *);
extern struct resource *platform_get_resource(struct platform_device *, unsigned int, unsigned int);
extern void *devm_platform_ioremap_resource(struct platform_device *, unsigned int);

static volatile unsigned int *bar_reg;

static int plat_probe(struct platform_device *pdev) {
  struct resource *res = platform_get_resource(pdev, IORESOURCE_MEM, 0);
  unsigned int *bar;
  if (!res) return -19;
  bar = (unsigned int *)devm_platform_ioremap_resource(pdev, 0);
  if ((unsigned long)bar >= (unsigned long)-4095) return -19; /* IS_ERR */
  bar_reg = (volatile unsigned int *)bar;
  if (bar[0] != 0x4C4F4F53u) return -19; /* 'LOOS' magic the host pokes in */
  bar[1]++;
  printk("platmod: probed\n");
  return 0;
}
static int plat_remove(struct platform_device *pdev) {
  (void)pdev;
  if (bar_reg) bar_reg[2] = 0xBEEF;
  return 0;
}
static struct platform_driver plat_drv = { plat_probe, plat_remove, "loos-plat", 0 };

static const char __mod_license[] __attribute__((section(".modinfo"), used)) = "license=GPL";
static const char __mod_vermagic[] __attribute__((section(".modinfo"), used)) = "vermagic=6.8.0-loos x86_64 SMP preempt mod_unload";
static const char __mod_name[] __attribute__((section(".modinfo"), used)) = "name=platmod";
static const char __mod_depends[] __attribute__((section(".modinfo"), used)) = "depends=";

struct modversion { unsigned long crc; char name[56]; };
__attribute__((section("__versions"), used)) static const struct modversion platmod_versions[] = {
  { 0xA0010001UL, "printk" },
  { 0xA001000CUL, "module_layout" },
  { 0xA001004AUL, "__platform_driver_register" },
  { 0xA001004CUL, "platform_driver_unregister" },
  { 0xA001004DUL, "platform_get_resource" },
  { 0xA001004EUL, "devm_platform_ioremap_resource" },
};

int init_module(void) { return __platform_driver_register(&plat_drv, 0); }
void cleanup_module(void) { platform_driver_unregister(&plat_drv); }
