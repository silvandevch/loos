/*
 * Real clang-built Linux misc char driver fixture for loos-kmod tests.
 * Regenerate with tools/build_driver_fixtures.sh.
 * The echo IOCTL (0x222000) increments the first two user bytes, matching
 * the hand-assembled guest in testdata.rs.
 */
typedef unsigned long size_t;
extern int printk(const char *fmt, ...);
extern unsigned long copy_from_user(void *to, const void *from, unsigned long n);
extern unsigned long copy_to_user(void *to, const void *from, unsigned long n);

struct file_operations {
  void *owner; void *llseek;
  long (*read)(void *, char *, unsigned long, long *);
  long (*write)(void *, const char *, unsigned long, long *);
  void *read_iter; void *write_iter; void *iopoll; void *iterate; void *iterate_shared; void *poll;
  long (*unlocked_ioctl)(void *, unsigned int, unsigned long);
  void *compat; void *fsync; void *lock; void *flock; void *release_;
  int (*open)(void *, void *);
};

static long test_read(void *f, char *buf, unsigned long count, long *pos) {
  (void)f; (void)buf; (void)count; (void)pos; return 0;
}
static long test_write(void *f, const char *buf, unsigned long count, long *pos) {
  (void)f; (void)buf; (void)pos; return (long)count;
}
static int test_open(void *inode, void *file) { (void)inode; (void)file; return 0; }
static long test_ioctl(void *f, unsigned int cmd, unsigned long arg) {
  char kbuf[2];
  (void)f;
  if (cmd != 0x222000) return -25;
  if (copy_from_user(kbuf, (void *)arg, 2)) return -14;
  kbuf[0]++; kbuf[1]++;
  if (copy_to_user((void *)arg, kbuf, 2)) return -14;
  return 2;
}
static const struct file_operations test_fops = {
  .read = test_read, .write = test_write, .unlocked_ioctl = test_ioctl, .open = test_open,
};

struct miscdevice { int minor; const char *name; const struct file_operations *fops; char _pad[32]; };
extern int misc_register(struct miscdevice *);
extern int misc_deregister(struct miscdevice *);
static struct miscdevice test_misc = { .minor = -1, .name = "loos_test", .fops = &test_fops };

static const char __mod_license[] __attribute__((section(".modinfo"), used)) = "license=GPL";
static const char __mod_vermagic[] __attribute__((section(".modinfo"), used)) = "vermagic=6.8.0-loos x86_64 SMP preempt mod_unload";
static const char __mod_name[] __attribute__((section(".modinfo"), used)) = "name=loos_test";
static const char __mod_depends[] __attribute__((section(".modinfo"), used)) = "depends=";

struct modversion { unsigned long crc; char name[56]; };
__attribute__((section("__versions"), used)) static const struct modversion loos_versions[] = {
  { 0xA0010001UL, "printk" },
  { 0xA0010004UL, "misc_register" },
  { 0xA0010005UL, "misc_deregister" },
  { 0xA0010009UL, "copy_to_user" },
  { 0xA001000AUL, "copy_from_user" },
  { 0xA001000CUL, "module_layout" },
};

int init_module(void) {
  printk("loos_test: init\n");
  return misc_register(&test_misc);
}
void cleanup_module(void) { misc_deregister(&test_misc); }
