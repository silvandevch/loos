/* CFError and the CFBundle/CFError string keys that tools read through CoreFoundation. The value
 * logic lives on NSError (nsexception.m); these are the C entry points and the constant keys. */
#include "foundation.h"

@interface NSCharacterSet : NSObject
+ (id)whitespaceAndNewlineCharacterSet;
@end
@interface NSError (CFError)
- (id)localizedDescription;
- (id)localizedFailureReason;
- (id)localizedRecoverySuggestion;
@end
@interface NSString (CFCompat)
- (id)initWithUTF8String:(const char *)s;
- (id)initWithCString:(const char *)s encoding:(NSUInteger)e;
- (id)initWithBytes:(const void *)b length:(NSUInteger)n encoding:(NSUInteger)e;
- (id)dataUsingEncoding:(NSUInteger)e allowLossyConversion:(BOOL)lossy;
- (id)stringByTrimmingCharactersInSet:(id)set;
@end
@interface NSMutableString (CFCompat)
- (void)setString:(id)s;
@end

/* CFBundle dictionary keys. */
const void *kCFBundleNameKey = CFSTR("CFBundleName");
const void *kCFBundleDisplayNameKey = CFSTR("CFBundleDisplayName");
const void *kCFBundleIdentifierKey = CFSTR("CFBundleIdentifier");
const void *kCFBundleVersionKey = CFSTR("CFBundleVersion");
const void *kCFBundleExecutableKey = CFSTR("CFBundleExecutable");
const void *kCFBundleShortVersionStringKey = CFSTR("CFBundleShortVersionString");
const void *kCFBundlePackageTypeKey = CFSTR("CFBundlePackageType");
const void *kCFBundleSignatureKey = CFSTR("CFBundleSignature");
const void *kCFBundleInfoDictionaryVersionKey = CFSTR("CFBundleInfoDictionaryVersion");
const void *kCFBundleDevelopmentRegionKey = CFSTR("CFBundleDevelopmentRegion");
const void *kCFBundleLocalizationsKey = CFSTR("CFBundleLocalizations");
const void *kCFBundleIconFileKey = CFSTR("CFBundleIconFile");
const void *kCFBundleHelpBookFolderKey = CFSTR("CFBundleHelpBookFolder");
const void *kCFBundleHelpBookNameKey = CFSTR("CFBundleHelpBookName");
const void *_kCFSystemVersionBuildVersionKey = CFSTR("ProductBuildVersion");
const void *_kCFSystemVersionProductNameKey = CFSTR("ProductName");
const void *_kCFSystemVersionProductVersionKey = CFSTR("ProductVersion");
const void *_kCFSystemVersionProductCopyrightKey = CFSTR("ProductCopyright");

/* CFError domains. */
const void *kCFErrorDomainPOSIX = CFSTR("NSPOSIXErrorDomain");
const void *kCFErrorDomainOSStatus = CFSTR("NSOSStatusErrorDomain");
const void *kCFErrorDomainMach = CFSTR("NSMachErrorDomain");
const void *kCFErrorDomainCocoa = CFSTR("NSCocoaErrorDomain");
const void *kCFErrorLocalizedDescriptionKey = CFSTR("NSLocalizedDescription");
const void *kCFErrorLocalizedFailureReasonKey = CFSTR("NSLocalizedFailureReason");
const void *kCFErrorLocalizedRecoverySuggestionKey = CFSTR("NSLocalizedRecoverySuggestion");
const void *kCFErrorUnderlyingErrorKey = CFSTR("NSUnderlyingError");
const void *kCFErrorURLKey = CFSTR("NSURL");
const void *kCFErrorFilePathKey = CFSTR("NSFilePath");

#define ERR(o) ((NSError *)(o))

const void *CFErrorCreate(CFAllocatorRef a, const void *domain, CFIndex code, const void *userInfo) {
    (void)a;
    return [[NSError alloc] initWithDomain:(id)domain code:code userInfo:(id)userInfo];
}
const void *CFErrorGetDomain(const void *e) { return e ? (const void *)ERR(e)->_domain : 0; }
CFIndex CFErrorGetCode(const void *e) { return e ? ERR(e)->_code : 0; }
const void *CFErrorCopyUserInfo(const void *e) { return e && ERR(e)->_userInfo ? (const void *)[ERR(e)->_userInfo retain] : 0; }
const void *CFErrorCopyDescription(const void *e) { return e ? (const void *)[[ERR(e) localizedDescription] retain] : 0; }
const void *CFErrorCopyFailureReason(const void *e) { return e ? (const void *)[[ERR(e) localizedFailureReason] retain] : 0; }
const void *CFErrorCopyRecoverySuggestion(const void *e) { return e ? (const void *)[[ERR(e) localizedRecoverySuggestion] retain] : 0; }
CFTypeID CFErrorGetTypeID(void) { return 30; }

/* CFString helpers that Foundation and tools reach for through the C API. */
id CFStringCreateArrayBySeparatingStrings(CFAllocatorRef a, id s, id sep) {
    (void)a;
    return [[s componentsSeparatedByString:sep] retain];
}
const void *CFStringCreateExternalRepresentation(CFAllocatorRef a, id s, CFStringEncoding enc, UInt8 loss) {
    (void)a;
    return [[s dataUsingEncoding:(NSUInteger)enc allowLossyConversion:loss != 0] retain];
}
void CFStringTrimWhitespace(void *s) {
    id trimmed = [(id)s stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
    [(NSMutableString *)s setString:trimmed];
}
Boolean CFStringGetFileSystemRepresentation(const void *s, char *buf, CFIndex max) {
    const char *u = [(id)s UTF8String];
    if (!u || !buf || max <= 0) return 0;
    size_t n = strlen(u);
    if (n >= (size_t)max) return 0;
    memcpy(buf, u, n + 1);
    return 1;
}
const void *CFStringCreateWithFileSystemRepresentation(CFAllocatorRef a, const char *buf) {
    (void)a;
    return buf ? [[NSString alloc] initWithUTF8String:buf] : 0;
}
const void *CFStringCreateWithBytesNoCopy(CFAllocatorRef a, const UInt8 *b, CFIndex n, CFStringEncoding e, Boolean ext) {
    (void)a; (void)ext;
    return b ? [[NSString alloc] initWithBytes:b length:(NSUInteger)n encoding:(NSUInteger)e] : 0;
}
const void *CFStringCreateWithCStringNoCopy(CFAllocatorRef a, const char *c, CFStringEncoding e) {
    (void)a;
    return c ? [[NSString alloc] initWithCString:c encoding:(NSUInteger)e] : 0;
}

/* OpenDirectory and NSURL dictionary keys. */
const void *kODAttributeTypeRecordName = CFSTR("dsAttrTypeStandard:RecordName");
const void *kODAttributeTypeUniqueID = CFSTR("dsAttrTypeStandard:UniqueID");
const void *kODAttributeTypePrimaryGroupID = CFSTR("dsAttrTypeStandard:PrimaryGroupID");
const void *kODAttributeTypeNFSHomeDirectory = CFSTR("dsAttrTypeStandard:NFSHomeDirectory");
const void *kODAttributeTypeUserShell = CFSTR("dsAttrTypeStandard:UserShell");
const void *kODRecordTypeUsers = CFSTR("dsRecTypeStandard:Users");
const void *kODRecordTypeGroups = CFSTR("dsRecTypeStandard:Groups");
const void *NSURLIsDirectoryKey = CFSTR("NSURLIsDirectoryKey");
const void *NSURLIsRegularFileKey = CFSTR("NSURLIsRegularFileKey");
const void *NSURLFileSizeKey = CFSTR("NSURLFileSizeKey");
const void *NSURLContentModificationDateKey = CFSTR("NSURLContentModificationDateKey");
