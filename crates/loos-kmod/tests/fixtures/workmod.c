/*
 * Real clang-built Linux deferred-work fixture for loos-kmod tests.
 * Regenerate with tools/build_driver_fixtures.sh.
 * Exercises the deferred-execution surface real drivers live on:
 * schedule_work (__queue_work running work_fn, which completes a
 * completion), a timer_list armed with mod_timer at jiffies+50 whose
 * callback re-queues the work, and wait_for_completion_timeout from the
 * ioctl path. Counters are read back over the misc device:
 *   0x222010 -> u32 work_count    0x222011 -> u32 timer_count
 *   0x222012 -> wait_for_completion_timeout(100) as the ioctl result
 */
typedef unsigned long size_t;
extern int printk(const char *fmt, ...);
extern unsigned long copy_from_user(void *to, const void *from, unsigned long n);
extern unsigned long copy_to_user(void *to, const void *from, unsigned long n);
extern unsigned long jiffies;

struct work_struct {
  unsigned long data;
  void *entry_next;
  void *entry_prev;
  void (*func)(void *);
};
struct timer_list {
  void *entry_next;
  void *entry_prev;
  unsigned long expires;
  void (*function)(void *);
  unsigned int flags;
  char _pad[36];
};
struct completion {
  unsigned int done;
  char _pad[64];
};
extern int __queue_work(void *, struct work_struct *);
extern int mod_timer(struct timer_list *, unsigned long);
extern void complete(struct completion *);
extern long wait_for_completion_timeout(struct completion *, long);

static unsigned int work_count;
static unsigned int timer_count;
static struct completion my_completion; /* zero-init: done == 0, like init_completion */

static void my_work_fn(void *w) {
  (void)w;
  work_count++;
  complete(&my_completion);
}
static struct work_struct my_work = { 0, 0, 0, my_work_fn };

static void my_timer_fn(void *t) {
  (void)t;
  timer_count++;
  __queue_work(0, &my_work);
}
static struct timer_list my_timer;

struct file_operations {
  void *owner; void *llseek;
  long (*read)(void *, char *, unsigned long, long *);
  long (*write)(void *, const char *, unsigned long, long *);
  void *read_iter; void *write_iter; void *iopoll; void *iterate; void *iterate_shared; void *poll;
  long (*unlocked_ioctl)(void *, unsigned int, unsigned long);
  void *compat; void *fsync; void *lock; void *flock; void *release_;
  int (*open)(void *, void *);
};

static long workmod_read(void *f, char *buf, unsigned long count, long *pos) {
  (void)f; (void)buf; (void)count; (void)pos; return 0;
}
static long workmod_write(void *f, const char *buf, unsigned long count, long *pos) {
  (void)f; (void)buf; (void)pos; return (long)count;
}
static int workmod_open(void *inode, void *file) { (void)inode; (void)file; return 0; }
static long workmod_ioctl(void *f, unsigned int cmd, unsigned long arg) {
  unsigned int v;
  (void)f;
  switch (cmd) {
    case 0x222010:
      v = work_count;
      return copy_to_user((void *)arg, &v, 4) ? -14 : 4;
    case 0x222011:
      v = timer_count;
      return copy_to_user((void *)arg, &v, 4) ? -14 : 4;
    case 0x222012:
      return wait_for_completion_timeout(&my_completion, 100);
    default:
      return -25;
  }
}
static const struct file_operations workmod_fops = {
  .read = workmod_read, .write = workmod_write, .unlocked_ioctl = workmod_ioctl, .open = workmod_open,
};

struct miscdevice { int minor; const char *name; const struct file_operations *fops; char _pad[32]; };
extern int misc_register(struct miscdevice *);
extern int misc_deregister(struct miscdevice *);
static struct miscdevice workmod_misc = { .minor = -1, .name = "workmod", .fops = &workmod_fops };

static const char __mod_license[] __attribute__((section(".modinfo"), used)) = "license=GPL";
static const char __mod_vermagic[] __attribute__((section(".modinfo"), used)) = "vermagic=6.8.0-loos x86_64 SMP preempt mod_unload";
static const char __mod_name[] __attribute__((section(".modinfo"), used)) = "name=workmod";
static const char __mod_depends[] __attribute__((section(".modinfo"), used)) = "depends=";

struct modversion { unsigned long crc; char name[56]; };
__attribute__((section("__versions"), used)) static const struct modversion workmod_versions[] = {
  { 0xA0010001UL, "printk" },
  { 0xA0010004UL, "misc_register" },
  { 0xA0010005UL, "misc_deregister" },
  { 0xA0010009UL, "copy_to_user" },
  { 0xA001000AUL, "copy_from_user" },
  { 0xA001000CUL, "module_layout" },
  { 0xA001002DUL, "__queue_work" },
  { 0xA001002EUL, "mod_timer" },
  { 0xA001002FUL, "complete" },
  { 0xA0010030UL, "wait_for_completion_timeout" },
  { 0xA0010031UL, "jiffies" },
};

int init_module(void) {
  my_timer.function = my_timer_fn;
  mod_timer(&my_timer, jiffies + 50);
  __queue_work(0, &my_work);
  printk("workmod: init\n");
  return misc_register(&workmod_misc);
}
void cleanup_module(void) { misc_deregister(&workmod_misc); }
