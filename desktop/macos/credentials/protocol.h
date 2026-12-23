#import <Foundation/Foundation.h>
#import <Security/Security.h>
#import <CommonCrypto/CommonDigest.h>
#import <xpc/xpc.h>

#define TUKA_APP_ID "com.arloor.tuka"
#define TUKA_SERVICE_ID TUKA_APP_ID ".credentials"

// A bundle identifier alone can be copied. Pin the other end to the same
// leaf certificate as this process, including for non-Apple signing identities.
static bool require_peer(xpc_connection_t connection, const char *identifier) {
    SecCodeRef code = NULL;
    if (SecCodeCopySelf(kSecCSDefaultFlags, &code) != errSecSuccess) return false;
    CFDictionaryRef info = NULL;
    OSStatus status = SecCodeCopySigningInformation(code, kSecCSSigningInformation, &info);
    CFRelease(code);
    if (status != errSecSuccess) return false;
    NSDictionary *signing = CFBridgingRelease(info);
    NSArray *chain = signing[(__bridge id)kSecCodeInfoCertificates];
    if (!chain.count) return false;
    NSData *leaf = CFBridgingRelease(SecCertificateCopyData((__bridge SecCertificateRef)chain[0]));
    if (!leaf.length) return false;
    // The Apple requirement language's H"..." certificate literal is SHA-1.
    unsigned char digest[CC_SHA1_DIGEST_LENGTH];
    CC_SHA1(leaf.bytes, (CC_LONG)leaf.length, digest);
    NSMutableString *req = [NSMutableString stringWithFormat:@"identifier \"%s\" and certificate leaf = H\"", identifier];
    for (size_t i = 0; i < sizeof digest; i++) [req appendFormat:@"%02x", digest[i]];
    [req appendString:@"\""];
    return xpc_connection_set_peer_code_signing_requirement(connection, req.UTF8String) == 0;
}
