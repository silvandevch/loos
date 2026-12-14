/*
 * Real clang-built Linux module-parameter fixture for loos-kmod tests.
 * Regenerate with tools/build_driver_fixtures.sh.
 * Declares three module parameters the way module_param() does in a real
 * kernel build — int/bool/charp kernel_param structs named __param_<x>
 * pointing at the kernel's param_ops_<type> tables — and uses `bump`
 * (the per-byte IOCTL increment) so a test can observe the loader having
 * applied insmod-style name=value arguments before init_module ran.
 */
typedef unsigned long size_t;
extern int printk(const char *fmt, ...);
extern unsigned long copy_from_user(void *to, const void *from, unsigned long n);
extern unsigned long copy_to_user(void *to, const void *from, unsigned long n);

struct kernel_param;
struct kernel_param_ops {
  unsigned int flags;
  int (*set)(const char *val, const struct kernel_param *kp);
  int (*get)(char *buffer, const struct kernel_param *kp);
  void (*free)(void *arg);
  const struct kernel_param_ops *next;
};
struct kernel_param {
  const char *name;
  const struct kernel_param_ops *ops;
  unsigned short perm;
  short level;
  union { void *arg; const void *value; };
};
extern const struct kernel_param_ops param_ops_int;
extern const struct kernel_param_ops param_ops_bool;
extern const struct kernel_param_ops param_ops_charp;

/* Same expansion shape as include/linux/moduleparam.h module_param(). */
#define module_param(name, type, perm) \
  static const struct kernel_param __param_##name \
    __attribute__((used)) = { "parammod." #name, &param_ops_##type, (perm), 0, &name }

static int bump = 1;
static int verbose = 0;
static char *label = "unset";
module_param(bump, int, 0644);
module_param(verbose, bool, 0644);
module_param(label, charp, 0644);

struct file_operations {
  void *owner; void *llseek;
  long (*read)(void *, char *, unsigned long, long *);
  long (*write)(void *, const char *, unsigned long, long *);
  void *read_iter; void *write_iter; void *iopoll; void *iterate; void *iterate_shared; void *poll;
  long (*unlocked_ioctl)(void *, unsigned int, unsigned long);
  void *compat; void *fsync; void *lock; void *flock; void *release_;
  int (*open)(void *, void *);
};

static long parammod_read(void *f, char *buf, unsigned long count, long *pos) {
  (void)f; (void)buf; (void)count; (void)pos; return 0;
}
static long parammod_write(void *f, const char *buf, unsigned long count, long *pos) {
  (void)f; (void)buf; (void)pos; return (long)count;
}
static int parammod_open(void *inode, void *file) { (void)inode; (void)file; return 0; }
static long parammod_ioctl(void *f, unsigned int cmd, unsigned long arg) {
  char kbuf[2];
  (void)f;
  if (cmd != 0x222000) return -25;
  if (copy_from_user(kbuf, (void *)arg, 2)) return -14;
  kbuf[0] += (char)bump; kbuf[1] += (char)bump;
  if (copy_to_user((void *)arg, kbuf, 2)) return -14;
  return 2;
}
static const struct file_operations parammod_fops = {
  .read = parammod_read, .write = parammod_write, .unlocked_ioctl = parammod_ioctl, .open = parammod_open,
};

struct miscdevice { int minor; const char *name; const struct file_operations *fops; char _pad[32]; };
extern int misc_register(struct miscdevice *);
extern int misc_deregister(struct miscdevice *);
static struct miscdevice parammod_misc = { .minor = -1, .name = "parammod", .fops = &parammod_fops };

static const char __mod_license[] __attribute__((section(".modinfo"), used)) = "license=GPL";
static const char __mod_vermagic[] __attribute__((section(".modinfo"), used)) = "vermagic=6.8.0-loos x86_64 SMP preempt mod_unload";
static const char __mod_name[] __attribute__((section(".modinfo"), used)) = "name=parammod";
static const char __mod_depends[] __attribute__((section(".modinfo"), used)) = "depends=";
static const char __mod_parm_bump[] __attribute__((section(".modinfo"), used)) = "parmtype=bump:int";
static const char __mod_parm_verbose[] __attribute__((section(".modinfo"), used)) = "parmtype=verbose:bool";
static const char __mod_parm_label[] __attribute__((section(".modinfo"), used)) = "parmtype=label:charp";

struct modversion { unsigned long crc; char name[56]; };
__attribute__((section("__versions"), used)) static const struct modversion parammod_versions[] = {
  { 0xA0010001UL, "printk" },
  { 0xA0010004UL, "misc_register" },
  { 0xA0010005UL, "misc_deregister" },
  { 0xA0010009UL, "copy_to_user" },
  { 0xA001000AUL, "copy_from_user" },
  { 0xA001000CUL, "module_layout" },
  { 0xA0010016UL, "param_ops_int" },
  { 0xA001001AUL, "param_ops_bool" },
  { 0xA001001BUL, "param_ops_charp" },
};

int init_module(void) {
  printk("parammod: bump=%d verbose=%d label=%s\n", bump, verbose, label);
  return misc_register(&parammod_misc);
}
void cleanup_module(void) { misc_deregister(&parammod_misc); }
