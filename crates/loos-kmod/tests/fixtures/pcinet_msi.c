/*
 * Real clang-built PCI+net Linux driver fixture (MSI variant) for
 * loos-kmod tests: same probe shape as pcinet.c, but interrupts come
 * from pci_alloc_irq_vectors(PCI_IRQ_MSI) + pci_irq_vector instead of
 * the legacy INTx line. Regenerate with tools/build_driver_fixtures.sh.
 */
typedef unsigned long size_t;
typedef unsigned short u16;
typedef unsigned int u32;
typedef unsigned long u64;

extern int printk(const char *fmt, ...);
extern void *memcpy(void *dst, const void *src, unsigned long n);
extern char *strcpy(char *dst, const char *src);

/* linux/pci.h interrupt-type flags. */
#define PCI_IRQ_LEGACY (1 << 0)
#define PCI_IRQ_MSI (1 << 1)
#define PCI_IRQ_MSIX (1 << 2)

struct loos_pci_dev {
  u16 vendor, device, subsystem_vendor, subsystem;
  u32 class; u32 irq; u64 bar0_phys; u64 bar0_size;
};
struct pci_device_id {
  u32 vendor, device, subvendor, subdevice, class, class_mask;
  unsigned long driver_data;
};
struct pci_driver {
  const char *name;
  const struct pci_device_id *id_table;
  int (*probe)(struct loos_pci_dev *, const struct pci_device_id *);
  void (*remove)(struct loos_pci_dev *);
};
extern int __pci_register_driver(struct pci_driver *, void *);
extern void pci_unregister_driver(struct pci_driver *);
extern int pci_enable_device(struct loos_pci_dev *);
extern void *pci_iomap(struct loos_pci_dev *, int, unsigned long);
extern int pci_alloc_irq_vectors(struct loos_pci_dev *, int, int, unsigned int);
extern void pci_free_irq_vectors(struct loos_pci_dev *);
extern int pci_irq_vector(struct loos_pci_dev *, unsigned int);
extern void *dma_alloc_coherent(void *, unsigned long, unsigned long *, unsigned int);
extern int request_irq(unsigned int, long (*)(int, void *), unsigned long, const char *, void *);
extern void free_irq(unsigned int, void *);
extern void *alloc_etherdev_mqs(unsigned long, unsigned int);
extern int register_netdev(void *);
extern void unregister_netdev(void *);
extern void free_netdev(void *);

struct net_device_ops {
  void *ndo_init; void *ndo_uninit;
  int (*ndo_open)(void *);
  void *ndo_stop;
  int (*ndo_start_xmit)(void *, void *);
};

static volatile u32 *bar_reg;
static volatile u32 *dma_counter;
static unsigned int saved_irq;
static void *netdev;
unsigned long loos_dma_addr;

static long loos_isr(int irq, void *dev_id) {
  (void)irq;
  (*(volatile u32 *)dev_id)++;
  return 1; /* IRQ_HANDLED */
}

static int loos_xmit(void *skb, void *dev) {
  unsigned char *data;
  u32 len;
  (void)dev;
  data = *(unsigned char **)((char *)skb + 32);
  len = *(u32 *)((char *)skb + 24);
  if (bar_reg) memcpy((void *)bar_reg, data, len);
  return 0;
}
static int loos_net_open(void *dev) { (void)dev; return 0; }
static const struct net_device_ops loos_ops = { .ndo_open = loos_net_open, .ndo_start_xmit = loos_xmit };

static int loos_probe(struct loos_pci_dev *pdev, const struct pci_device_id *id) {
  void *dma;
  int rc, nvec;
  (void)id;
  rc = pci_enable_device(pdev);
  if (rc) return rc;
  bar_reg = (volatile u32 *)pci_iomap(pdev, 0, 0);
  if (!bar_reg) return -12;
  if (*bar_reg != 0x4C4F4F53u) return -19; /* 'LOOS' magic the host pokes into BAR0 */
  dma = dma_alloc_coherent(pdev, 16, &loos_dma_addr, 0);
  if (!dma) return -12;
  *(volatile u32 *)dma = 0;
  dma_counter = (volatile u32 *)dma;
  /* Message-signaled interrupts: allocate one MSI vector, bind the ISR. */
  nvec = pci_alloc_irq_vectors(pdev, 1, 1, PCI_IRQ_MSI);
  if (nvec < 0) return nvec;
  saved_irq = (unsigned int)pci_irq_vector(pdev, 0);
  printk("loos_pcinet_msi: vector=%d\n", (int)saved_irq);
  rc = request_irq(saved_irq, loos_isr, 0, "loos_pcinet_msi", dma);
  if (rc) return rc;
  printk("loos_pcinet_msi: probe\n");
  netdev = alloc_etherdev_mqs(0, 0);
  if (!netdev) return -12;
  strcpy((char *)netdev + 0x180, "ethX");
  *(void **)((char *)netdev + 0x188) = (void *)&loos_ops;
  return register_netdev(netdev);
}

static void loos_remove(struct loos_pci_dev *pdev) {
  free_irq(saved_irq, (void *)dma_counter);
  pci_free_irq_vectors(pdev);
  if (netdev) {
    unregister_netdev(netdev);
    free_netdev(netdev);
    netdev = 0;
  }
}

static const struct pci_device_id loos_id_table[] = {
  { 0x8086, 0x100E, 0xFFFFFFFFu, 0xFFFFFFFFu, 0x020000, 0xFFFF00, 0 },
  { 0, 0, 0, 0, 0, 0, 0 },
};
static struct pci_driver loos_pci_drv = {
  .name = "loos_pcinet_msi", .id_table = loos_id_table, .probe = loos_probe, .remove = loos_remove,
};

static const char __mod_license[] __attribute__((section(".modinfo"), used)) = "license=GPL";
static const char __mod_vermagic[] __attribute__((section(".modinfo"), used)) = "vermagic=6.8.0-loos x86_64 SMP preempt mod_unload";
static const char __mod_alias[] __attribute__((section(".modinfo"), used)) = "alias=pci:v00008086d0000100Esv00008086sd00001234bc02sc00i00";
static const char __mod_name[] __attribute__((section(".modinfo"), used)) = "name=loos_pcinet_msi";

struct modversion { unsigned long crc; char name[56]; };
__attribute__((section("__versions"), used)) static const struct modversion loos_versions[] = {
  { 0xA0010001UL, "printk" },
  { 0xA0010006UL, "__pci_register_driver" },
  { 0xA0010007UL, "alloc_etherdev_mqs" },
  { 0xA0010008UL, "register_netdev" },
  { 0xA001000CUL, "module_layout" },
  { 0xA001000DUL, "pci_enable_device" },
  { 0xA001000EUL, "pci_iomap" },
  { 0xA001000FUL, "dma_alloc_coherent" },
  { 0xA0010011UL, "request_irq" },
  { 0xA0010028UL, "pci_alloc_irq_vectors" },
  { 0xA0010029UL, "pci_irq_vector" },
  { 0xA001002AUL, "pci_free_irq_vectors" },
};

int init_module(void) { return __pci_register_driver(&loos_pci_drv, 0); }
void cleanup_module(void) { pci_unregister_driver(&loos_pci_drv); }
