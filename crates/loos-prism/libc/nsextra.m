/* Foundation pieces macOS command-line tools use but Prism had no class for: the manual
 * autorelease pool, NSFileHandle (file descriptors wrapped as objects) and the exception
 * type info the Objective-C personality looks up for @catch (NSException *). */
#include "foundation.h"

void *objc_autoreleasePoolPush(void);
void objc_autoreleasePoolPop(void *);

/* ---------------------------------------------------------------- NSAutoreleasePool */

@interface NSAutoreleasePool : NSObject { @public void *_token; }
+ (void)addObject:(id)o;
+ (void)showPools;
- (void)addObject:(id)o;
- (void)drain;
- (void)emptyPool;
@end

@implementation NSAutoreleasePool
+ (void)addObject:(id)o { (void)o; }
+ (void)showPools {}
- (id)init {
    _token = objc_autoreleasePoolPush();
    return self;
}
- (void)addObject:(id)o { (void)o; }
- (void)emptyPool {}
- (void)drain {
    if (_token) {
        objc_autoreleasePoolPop(_token);
        _token = 0;
    }
}
- (void)release {
    [self drain];
    [super release];
}
- (id)autorelease { return self; }
- (void)dealloc {
    [self drain];
    [super dealloc];
}
@end

/* ---------------------------------------------------------------- NSFileHandle */

@interface NSFileHandle : NSObject { @public int _fd; }
+ (id)fileHandleForReadingAtPath:(NSString *)path;
+ (id)fileHandleForWritingAtPath:(NSString *)path;
+ (id)fileHandleForUpdatingAtPath:(NSString *)path;
+ (id)fileHandleWithStandardInput;
+ (id)fileHandleWithStandardOutput;
+ (id)fileHandleWithStandardError;
+ (id)fileHandleWithNullDevice;
- (id)initWithFileDescriptor:(int)fd closeOnDealloc:(BOOL)close;
- (id)initWithFileDescriptor:(int)fd;
- (int)fileDescriptor;
- (id)readDataOfLength:(NSUInteger)len;
- (id)readDataToEndOfFile;
- (id)availableData;
- (void)writeData:(NSData *)data;
- (void)closeFile;
- (unsigned long long)seekToEndOfFile;
- (void)seekToFileOffset:(unsigned long long)off;
- (unsigned long long)offsetInFile;
- (void)synchronizeFile;
- (void)truncateFileAtOffset:(unsigned long long)off;
- (void)readInBackgroundAndNotify;
- (void)waitForDataInBackgroundAndNotify;
- (void)setReadabilityHandler:(id)h;
- (void)setWriteabilityHandler:(id)h;
@end

@implementation NSFileHandle
+ (id)fileHandleForReadingAtPath:(NSString *)path {
    int fd = open([path UTF8String], O_RDONLY, 0);
    if (fd < 0) return nil;
    NSFileHandle *h = [[self alloc] initWithFileDescriptor:fd closeOnDealloc:YES];
    return [h autorelease];
}
+ (id)fileHandleForWritingAtPath:(NSString *)path {
    int fd = open([path UTF8String], O_WRONLY | O_CREAT | O_TRUNC, 0666);
    if (fd < 0) return nil;
    return [[[self alloc] initWithFileDescriptor:fd closeOnDealloc:YES] autorelease];
}
+ (id)fileHandleForUpdatingAtPath:(NSString *)path {
    int fd = open([path UTF8String], O_RDWR | O_CREAT, 0666);
    if (fd < 0) return nil;
    return [[[self alloc] initWithFileDescriptor:fd closeOnDealloc:YES] autorelease];
}
+ (id)fileHandleWithStandardInput { return [[[self alloc] initWithFileDescriptor:0] autorelease]; }
+ (id)fileHandleWithStandardOutput { return [[[self alloc] initWithFileDescriptor:1] autorelease]; }
+ (id)fileHandleWithStandardError { return [[[self alloc] initWithFileDescriptor:2] autorelease]; }
+ (id)fileHandleWithNullDevice {
    int fd = open("/dev/null", O_RDWR, 0);
    if (fd < 0) return nil;
    return [[[self alloc] initWithFileDescriptor:fd closeOnDealloc:YES] autorelease];
}
- (id)initWithFileDescriptor:(int)fd closeOnDealloc:(BOOL)close { (void)close; return [self initWithFileDescriptor:fd]; }
- (id)initWithFileDescriptor:(int)fd {
    _fd = fd;
    return self;
}
- (int)fileDescriptor { return _fd; }
- (id)readDataOfLength:(NSUInteger)len {
    if (_fd < 0 || len == 0) return [NSData data];
    void *b = malloc(len);
    if (!b) return nil;
    long n = read(_fd, b, len);
    if (n < 0) {
        free(b);
        return nil;
    }
    id d = [NSData dataWithBytes:b length:(NSUInteger)n];
    free(b);
    return d;
}
- (id)readDataToEndOfFile {
    if (_fd < 0) return [NSData data];
    size_t cap = 4096, len = 0;
    unsigned char *b = malloc(cap);
    if (!b) return nil;
    for (;;) {
        if (len == cap) {
            cap *= 2;
            unsigned char *n = realloc(b, cap);
            if (!n) {
                free(b);
                return nil;
            }
            b = n;
        }
        long n = read(_fd, b + len, cap - len);
        if (n < 0) {
            free(b);
            return nil;
        }
        if (n == 0) break;
        len += (size_t)n;
    }
    id d = [NSData dataWithBytes:b length:(NSUInteger)len];
    free(b);
    return d;
}
- (id)availableData { return [self readDataOfLength:4096]; }
- (void)writeData:(NSData *)data {
    if (_fd < 0 || !data) return;
    const unsigned char *p = [data bytes];
    NSUInteger n = [data length];
    while (n > 0) {
        long w = write(_fd, p, n);
        if (w <= 0) return;
        p += w;
        n -= (NSUInteger)w;
    }
}
- (void)closeFile {
    if (_fd >= 0 && _fd > 2) close(_fd);
    _fd = -1;
}
- (unsigned long long)seekToEndOfFile { return (unsigned long long)lseek(_fd, 0, SEEK_END); }
- (void)seekToFileOffset:(unsigned long long)off { lseek(_fd, (off_t)off, SEEK_SET); }
- (unsigned long long)offsetInFile { return (unsigned long long)lseek(_fd, 0, SEEK_CUR); }
- (void)synchronizeFile {}
- (void)truncateFileAtOffset:(unsigned long long)off { (void)off; }
- (void)readInBackgroundAndNotify {}
- (void)waitForDataInBackgroundAndNotify {}
- (void)setReadabilityHandler:(id)h { (void)h; }
- (void)setWriteabilityHandler:(id)h { (void)h; }
- (void)dealloc {
    [self closeFile];
    [super dealloc];
}
@end

/* ---------------------------------------------------------------- NSStringFromClass */

NSString *NSStringFromClass(Class c) {
    return _prism_cf_string(c ? class_getName(c) : "nil");
}
Class NSClassFromString(NSString *name) {
    return name ? objc_getClass([name UTF8String]) : nil;
}

/* ---------------------------------------------------------------- exception type info */

/* `@catch (NSException *e)` refers to this typeinfo; the personality compares t->cls against the
 * thrown object's class chain. It is filled in when NSException's own initializer runs. */
struct prism_ehtype { const void *vtable; const char *name; Class cls; };
extern void *objc_ehtype_vtable[3];
struct prism_ehtype OBJC_EHTYPE_$_NSException = { objc_ehtype_vtable + 2, "NSException", 0 };
