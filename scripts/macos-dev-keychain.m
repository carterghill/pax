// Standalone for local development only. securityd partitions self-signed
// programs by code hash, so keep the Keychain caller independent of Rust builds.
#import <Foundation/Foundation.h>
#import <Security/Security.h>
#include <bsm/libbsm.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

// The signed pax process creates a private socket pair before spawning us.
// Authenticate the kernel-provided peer token, never a PID supplied by argv.
static bool trustedParent(void) {
    audit_token_t peer;
    socklen_t length = sizeof(peer);
    if (getsockopt(STDIN_FILENO, SOL_LOCAL, LOCAL_PEERTOKEN, &peer, &length) ||
        length != sizeof(peer) || audit_token_to_pid(peer) != getppid() ||
        audit_token_to_euid(peer) != geteuid()) return false;

    NSDictionary *attributes = @{
        (__bridge NSString *)kSecGuestAttributeAudit: [NSData dataWithBytes:&peer length:sizeof(peer)]
    };
    SecCodeRef caller = NULL;
    if (SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attributes,
                                      kSecCSDefaultFlags, &caller)) return false;
    SecRequirementRef requirement = NULL;
    OSStatus status = SecRequirementCreateWithString(
        CFSTR("identifier \"com.carter.pax.dev\" and certificate leaf = H\"" PAX_DEV_CERT "\""),
        kSecCSDefaultFlags, &requirement);
    if (!status) {
        status = SecCodeCheckValidity(caller, kSecCSDefaultFlags, requirement);
        CFRelease(requirement);
    }
    CFRelease(caller);
    return status == errSecSuccess;
}

// Use the same file-based user Keychain and item names as keyring::macos.
// Only create a missing key on an explicit create request. Never replace one.
static OSStatus loadKey(SecKeychainRef chain, const char *service, const char *account,
                        bool create, uint8_t key[32]) {
    UInt32 size = 0;
    void *data = NULL;
    OSStatus status = SecKeychainFindGenericPassword(chain, (UInt32)strlen(service), service,
                                                     64, account, &size, &data, NULL);
    if (status == errSecItemNotFound && create) {
        status = SecRandomCopyBytes(kSecRandomDefault, 32, key);
        if (status) return status;
        status = SecKeychainAddGenericPassword(chain, (UInt32)strlen(service), service,
                                              64, account, 32, key, NULL);
        if (status) return status;
        status = SecKeychainFindGenericPassword(chain, (UInt32)strlen(service), service,
                                                64, account, &size, &data, NULL);
        if (!status && (size != 32 || memcmp(data, key, 32))) status = errSecDecode;
    }
    if (!status && size != 32) status = errSecDecode;
    if (!status) memcpy(key, data, 32);
    if (data) SecKeychainItemFreeContent(NULL, data);
    return status;
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc != 5 || !trustedParent()) return 1;
        const char *service = argv[1], *account = argv[2];
        if ((strcmp(service, "com.carter.pax.matrix-crypto") &&
             strcmp(service, "com.carter.pax.session-v1")) ||
            strlen(account) != 64 || strspn(account, "0123456789abcdef") != 64) return 1;

        OSStatus status = SecKeychainSetUserInteractionAllowed(!strcmp(argv[4], "prompt"));
        SecKeychainRef chain = NULL;
        if (!status) status = SecKeychainCopyDomainDefault(kSecPreferencesDomainUser, &chain);
        uint8_t key[32] = {0};
        if (!status) status = loadKey(chain, service, account, !strcmp(argv[3], "create"), key);
        if (chain) CFRelease(chain);

        // Only the authenticated socket receives a response. Never write a
        // secret to stdout, a command argument, the environment or a file.
        bool sent = write(STDIN_FILENO, &status, sizeof(status)) == sizeof(status) &&
                    (status || write(STDIN_FILENO, key, sizeof(key)) == sizeof(key));
        memset_s(key, sizeof(key), 0, sizeof(key));
        return sent ? 0 : 1;
    }
}
