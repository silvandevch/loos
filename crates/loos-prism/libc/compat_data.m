/* Data symbols macOS tools import from CoreFoundation, IOKit, Mach and XPC, plus the CFStream
 * surface. The values are singletons with the right storage; a program that only compares their
 * addresses (which is what the constants are for) behaves as on macOS. */
#include "foundation.h"

/* Empty collection singletons. `_prism_cf_init` gives them the concrete array/dictionary class. */
struct cfobj __NSArray0__struct;
struct cfobj __NSDictionary0__struct;

/* XPC object-type tokens. */
struct xpc_type_s { int kind; };
const struct xpc_type_s _xpc_type_connection = {1};
const struct xpc_type_s _xpc_type_endpoint = {2};
const struct xpc_type_s _xpc_type_null = {3};
const struct xpc_type_s _xpc_type_bool = {4};
const struct xpc_type_s _xpc_type_int64 = {5};
const struct xpc_type_s _xpc_type_uint64 = {6};
const struct xpc_type_s _xpc_type_double = {7};
const struct xpc_type_s _xpc_type_date = {8};
const struct xpc_type_s _xpc_type_data = {9};
const struct xpc_type_s _xpc_type_string = {10};
const struct xpc_type_s _xpc_type_uuid = {11};
const struct xpc_type_s _xpc_type_fd = {12};
const struct xpc_type_s _xpc_type_shmem = {13};
const struct xpc_type_s _xpc_type_array = {14};
const struct xpc_type_s _xpc_type_dictionary = {15};
const struct xpc_type_s _xpc_type_error = {16};

/* Mach RPC record and IPv6 wildcard address. */
const unsigned char NDR_record[24] = {0};
const unsigned char in6addr_any[16] = {0};

/* termcap's padding character. */
char PC = 0;

/* CFStream: LoOS has no run-loop stream implementation; a stream opens as unavailable, which is
 * how tools behave on a system where the URL cannot be opened. */
typedef struct __CFReadStream *CFReadStreamRef;
typedef struct __CFWriteStream *CFWriteStreamRef;
CFReadStreamRef CFReadStreamCreateWithFile(CFAllocatorRef a, const void *url) { (void)a; (void)url; return 0; }
Boolean CFReadStreamOpen(CFReadStreamRef s) { (void)s; return 0; }
void CFReadStreamClose(CFReadStreamRef s) { (void)s; }
CFIndex CFReadStreamRead(CFReadStreamRef s, UInt8 *buf, CFIndex n) { (void)s; (void)buf; (void)n; return -1; }
const void *CFReadStreamGetError(CFReadStreamRef s) { (void)s; return 0; }
CFWriteStreamRef CFWriteStreamCreateWithFile(CFAllocatorRef a, const void *url) { (void)a; (void)url; return 0; }
Boolean CFWriteStreamOpen(CFWriteStreamRef s) { (void)s; return 0; }
void CFWriteStreamClose(CFWriteStreamRef s) { (void)s; }
CFIndex CFWriteStreamWrite(CFWriteStreamRef s, const UInt8 *buf, CFIndex n) { (void)s; (void)buf; (void)n; return -1; }
const void *CFPropertyListCreateWithStream(CFAllocatorRef a, CFReadStreamRef s, CFOptionFlags opt, CFIndex fmt, CFIndex *fmtp, const void **err) {
    (void)a; (void)s; (void)opt;
    if (fmtp) *fmtp = 0;
    if (err) *err = 0;
    return 0;
}
