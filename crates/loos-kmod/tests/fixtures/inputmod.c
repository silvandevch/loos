/*
 * Real clang-built Linux input-device fixture for loos-kmod tests.
 * Regenerate with tools/build_driver_fixtures.sh.
 * Registers a subset `struct input_dev` (the layout the host documents:
 * name@0, id@24, evbit@32, keybit@48, relbit@144, absbit@160, swbit@176,
 * open@184, close@192, private@200), reports a key press + relative
 * motion at init, and reports more on misc ioctl 0x222030 so the host's
 * captured event stream can be asserted end-to-end.
 */
typedef unsigned long size_t;
typedef unsigned short u16;
extern int printk(const char *fmt, ...);

struct input_id { u16 bustype, vendor, product, version; };
struct input_dev {
  const char *name;
  const char *phys;
  const char *uniq;
  struct input_id id;
  unsigned long evbit[2];
  unsigned long keybit[12];
  unsigned long relbit[2];
  unsigned long absbit[2];
  unsigned long swbit[1];
  int (*open)(struct input_dev *);
  void (*close)(struct input_dev *);
  void *priv;
  char _pad[48];
};
extern struct input_dev *input_allocate_device(void);
extern void input_free_device(struct input_dev *);
extern int input_register_device(struct input_dev *);
extern void input_unregister_device(struct input_dev *);
extern void input_set_capability(struct input_dev *, unsigned int, unsigned int);
extern void input_report_key(struct input_dev *, unsigned int, int);
extern void input_report_rel(struct input_dev *, unsigned int, int);
extern void input_sync(struct input_dev *);

#define EV_KEY 1
#define EV_REL 2
#define EV_ABS 3
#define KEY_A 30
#define KEY_B 48
#define REL_X 0
#define ABS_X 0

static struct input_dev *idev;

struct file_operations {
  void *owner; void *llseek;
  long (*read)(void *, char *, unsigned long, long *);
  long (*write)(void *, const char *, unsigned long, long *);
  void *read_iter; void *write_iter; void *iopoll; void *iterate; void *iterate_shared; void *poll;
  long (*unlocked_ioctl)(void *, unsigned int, unsigned long);
  void *compat; void *fsync; void *lock; void *flock; void *release_;
  int (*open)(void *, void *);
};

static long inputmod_read(void *f, char *buf, unsigned long count, long *pos) {
  (void)f; (void)buf; (void)count; (void)pos; return 0;
}
static long inputmod_write(void *f, const char *buf, unsigned long count, long *pos) {
  (void)f; (void)buf; (void)pos; return (long)count;
}
static int inputmod_open(void *inode, void *file) { (void)inode; (void)file; return 0; }
static long inputmod_ioctl(void *f, unsigned int cmd, unsigned long arg) {
  (void)f; (void)arg;
  if (cmd != 0x222030) return -25;
  input_report_key(idev, KEY_B, 1);
  input_report_key(idev, KEY_B, 0);
  input_sync(idev);
  return 0;
}
static const struct file_operations inputmod_fops = {
  .read = inputmod_read, .write = inputmod_write, .unlocked_ioctl = inputmod_ioctl, .open = inputmod_open,
};

struct miscdevice { int minor; const char *name; const struct file_operations *fops; char _pad[32]; };
extern int misc_register(struct miscdevice *);
extern int misc_deregister(struct miscdevice *);
static struct miscdevice inputmod_misc = { .minor = -1, .name = "loos_input", .fops = &inputmod_fops };

static const char __mod_license[] __attribute__((section(".modinfo"), used)) = "license=GPL";
static const char __mod_vermagic[] __attribute__((section(".modinfo"), used)) = "vermagic=6.8.0-loos x86_64 SMP preempt mod_unload";
static const char __mod_name[] __attribute__((section(".modinfo"), used)) = "name=inputmod";
static const char __mod_depends[] __attribute__((section(".modinfo"), used)) = "depends=";

struct modversion { unsigned long crc; char name[56]; };
__attribute__((section("__versions"), used)) static const struct modversion inputmod_versions[] = {
  { 0xA0010001UL, "printk" },
  { 0xA0010004UL, "misc_register" },
  { 0xA0010005UL, "misc_deregister" },
  { 0xA001000CUL, "module_layout" },
  { 0xA001003EUL, "input_allocate_device" },
  { 0xA001003FUL, "input_register_device" },
  { 0xA0010040UL, "input_unregister_device" },
  { 0xA0010041UL, "input_free_device" },
  { 0xA0010042UL, "input_set_capability" },
  { 0xA0010043UL, "input_report_key" },
  { 0xA0010044UL, "input_report_rel" },
  { 0xA0010046UL, "input_sync" },
};

int init_module(void) {
  int rc;
  idev = input_allocate_device();
  if (!idev) return -12;
  idev->name = "loos-test-input";
  idev->phys = "isa0060/serio0/input0";
  idev->id.bustype = 0x11; /* BUS_I8042 */
  idev->id.vendor = 1;
  idev->id.product = 1;
  idev->id.version = 0xAB41;
  input_set_capability(idev, EV_KEY, KEY_A);
  input_set_capability(idev, EV_KEY, KEY_B);
  input_set_capability(idev, EV_REL, REL_X);
  input_set_capability(idev, EV_ABS, ABS_X);
  rc = input_register_device(idev);
  if (rc) return rc;
  input_report_key(idev, KEY_A, 1);
  input_report_rel(idev, REL_X, 5);
  input_sync(idev);
  printk("inputmod: registered\n");
  return misc_register(&inputmod_misc);
}
void cleanup_module(void) {
  input_unregister_device(idev);
  input_free_device(idev);
  idev = 0;
  misc_deregister(&inputmod_misc);
}
